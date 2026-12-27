// Isolated Linux fixture with develop's actual SQLite schema and mTLS scheduler.
const test = require('node:test');
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const { randomUUID } = require('node:crypto');
const fs = require('node:fs/promises');
const { createRequire } = require('node:module');
const os = require('node:os');
const path = require('node:path');
const readline = require('node:readline');
const { DatabaseSync } = require('node:sqlite');
const { setTimeout: sleep } = require('node:timers/promises');
const root =
  process.env.QL_PANEL_BASELINE_ROOT || path.resolve(__dirname, '../../..');
const base = createRequire(path.join(root, 'package.json'));
const binary =
  process.env.QL_SHADOW_BIN ||
  path.join(__dirname, '../../target/release/qinglong-server');
async function until(check, label) {
  const end = Date.now() + 15000;
  while (Date.now() < end) {
    const item = await check();
    if (item) return item;
    await sleep(50);
  }
  throw new Error('timed out: ' + label);
}
test(
  'Task definitions, timer replacement and Node handoff against develop',
  { timeout: 120000 },
  async (t) => {
    const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-plans-'));
    for (const name of ['config', 'bin', 'db/cron-exits', 'log', '.tmp'])
      await fs.mkdir(path.join(dir, name), { recursive: true });
    for (const name of ['shell', 'back'])
      await fs.symlink(path.join(root, name), path.join(dir, name), 'dir');
    await fs.writeFile(path.join(dir, '.env'), '');
    const secret = randomUUID();
    Object.assign(process.env, {
      QL_DIR: dir,
      QL_DATA_DIR: dir,
      QL_SCHEDULER: 'node',
      GRPC_PORT: '0',
      BIND_HOST_GRPC: '127.0.0.1',
      TZ: 'UTC',
      NODE_ENV: 'production',
      JWT_SECRET: secret,
      PATH: path.join(dir, 'bin') + ':' + process.env.PATH,
    });
    await fs.writeFile(
      path.join(dir, 'bin/task'),
      [
        '#!/bin/sh',
        'printf "%s %s %s %s\\n" "$ID" "$QL_TRIGGER_ID" "$real_time" "$no_delay" >> "$QL_DIR/events"',
        'echo "stdout for $ID"; echo "stderr for $ID" >&2',
        'if [ "$1" = tree ]; then',
        '  python3 -c \'import os,signal,time;os.setsid();signal.signal(signal.SIGTERM,signal.SIG_IGN);print(os.getpid(),file=open(os.environ["QL_DIR"]+"/descendant","w"));time.sleep(40)\' &',
        '  wait',
        'fi',
        'while test -f "$QL_DIR/block-$ID";do sleep 0.04;done',
        'if test "$1" = fail;then exit 9;fi',
        'exit 0',
        '',
      ].join('\n'),
      { mode: 0o700 },
    );
    base('reflect-metadata');
    base('typedi').Container.set('logger', console);
    const { sequelize } = base('./back/data');
    const { CrontabModel } = base('./back/data/cron');
    const { SystemModel } = base('./back/data/system');
    for (const name of [
      'runningInstance',
      'subscription',
      'dependence',
      'notify',
      'cronStats',
      'cronView',
      'env',
    ])
      base('./back/data/' + name);
    const sql = async (text, bind = []) =>
      (await sequelize.query(text, { bind }))[0];
    let child, address, grpc;
    const { scheduleStacks } = base('./back/schedule/data');
    const { keyvStore } = base('./back/shared/store');
    const db = path.join(dir, 'db/database.sqlite');
    const cache = new DatabaseSync(path.join(dir, 'db/keyv.sqlite'));
    const stop = async (signal = 'SIGTERM') => {
      if (child && child.exitCode === null && !child.signalCode) {
        const exited = once(child, 'exit');
        child.kill(signal);
        const [code] = await exited;
        if (signal === 'SIGTERM') assert.equal(code, 0);
      }
      child = null;
    };
    t.after(async () => {
      for (const file of await fs.readdir(dir))
        if (file.startsWith('block-')) await fs.unlink(path.join(dir, file));
      await stop('SIGKILL');
      for (const jobs of scheduleStacks.values())
        for (const job of jobs) job.cancel();
      scheduleStacks.clear();
      grpc?.getServer().forceShutdown();
      await keyvStore.disconnect();
      cache.close();
      await sequelize.close();
      await fs.rm(dir, { recursive: true, force: true });
    });
    await sequelize.sync();
    await base('./back/data/schemaMigrations').migrateSchema(sequelize);
    await SystemModel.create({
      type: 'systemConfig',
      info: { cronConcurrency: 1 },
    });
    const task = (id, fields = {}) =>
      CrontabModel.create({
        id,
        command: '0',
        name: 'control-' + id,
        schedule: '0 0 1 1 *',
        status: 1,
        isDisabled: 0,
        allow_multiple_instances: 0,
        recovery_from: Date.now() - 10000,
        ...fields,
      });
    const read = async (id) =>
      (await sql('SELECT * FROM CronTriggers WHERE id=$1', [id]))[0];
    const state = (id, value) =>
      until(async () => {
        const row = await read(id);
        return row?.state === value && row;
      }, id + ' ' + value);
    const lines = async () =>
      (await fs.readFile(path.join(dir, 'events'), 'utf8').catch(() => ''))
        .trim()
        .split('\n')
        .filter(Boolean);
    const block = (id) => fs.writeFile(path.join(dir, 'block-' + id), '');
    const release = (id) =>
      fs.rm(path.join(dir, 'block-' + id), { force: true });
    const expiration = Math.floor(Date.now() / 1000) + 3600;
    const token = base('jsonwebtoken').sign({ exp: expiration }, secret, {
      algorithm: 'HS384',
    });
    cache.exec(
      'CREATE TABLE IF NOT EXISTS keyv(key TEXT PRIMARY KEY,value TEXT)',
    );
    const store = (key, value) =>
      cache
        .prepare('INSERT OR REPLACE INTO keyv VALUES(?,?)')
        .run('keyv:' + key, JSON.stringify({ value }));
    store('authInfo', { token });
    store('lang', 'en');
    store(
      'apps',
      ['crons', 'crons:read'].map((scope) => ({
        scopes: [scope],
        tokens: [{ value: scope, expiration }],
      })),
    );
    const request = async (route, body, auth = token, key, method = 'PUT') => {
      const response = await fetch(address + route, {
        method,
        headers: {
          'content-type': 'application/json',
          ...(auth ? { authorization: 'Bearer ' + auth } : {}),
          ...(key ? { 'idempotency-key': key } : {}),
        },
        body: body === undefined ? undefined : JSON.stringify(body),
        signal: AbortSignal.timeout(12000),
      });
      const result = await response.json();
      require('./observe-cron.cjs')(response, method, result);
      return { status: response.status, body: result };
    };
    const health = () => request('/api/health', undefined, null, null, 'GET');
    const start = async (scope, options = {}) => {
      child = spawn(binary, ['--http', db, '0'], {
        env: {
          ...process.env,
          QL_RUST_SCHEDULER: 'native',
          QL_RUST_CRON_IDS: scope,
          ...options,
        },
        stdio: ['ignore', 'pipe', 'inherit'],
      });
      const output = readline.createInterface({ input: child.stdout });
      const [line] = await Promise.race([
        once(output, 'line'),
        once(child, 'exit').then(() => {
          throw new Error('no listener');
        }),
      ]);
      address = 'http://' + line;
      const response = await health();
      assert.equal(response.status, 200);
      assert.deepEqual(response.body.data.services, { http: true, grpc: true });
    };

    const api = async (
      method,
      route = '',
      body,
      expected = 200,
      auth = token,
    ) => {
      const res = await request(
        (auth?.startsWith('crons') ? '/open' : '/api') + '/crons' + route,
        body,
        auth,
        null,
        method,
      );
      assert.equal(
        res.status,
        expected,
        method + ' ' + route + ' ' + JSON.stringify(res.body),
      );
      if (expected === 200) assert.equal(res.body.code, 200);
      return res.body.data;
    };
    const get = (route = '', auth = token) =>
      api('GET', route, undefined, 200, auth);
    const row = async (id) =>
      (await CrontabModel.findByPk(id))?.get({ plain: true });
    const rules = async (id) =>
      (
        await sql(
          'SELECT schedule FROM CronPlanRules WHERE cron_id=$1 AND until IS NULL ORDER BY rule_index',
          [String(id)],
        )
      ).map((x) => x.schedule);
    const rule = '0 0 1 1 *',
      extra = '0 0 2 1 *';
    const payload = {
      name: '计划 A',
      command: '  task -m 3 node "repo/foo.js"  ',
      schedule: rule,
      extra_schedules: [{ schedule: extra }],
      labels: ['base'],
      task_before: 'echo ok',
      task_after: 'echo end',
      skip_if_pending: true,
      max_queue_wait: 60,
      catchup_seconds: 0,
      work_dir: 'app',
      sub_id: 9,
    };
    const { GrpcServerService } = base('./back/services/grpc');
    grpc = new GrpcServerService();
    const port = await grpc.initialize();
    base('./back/config').default.grpcPort = port;
    const handoff = { GRPC_PORT: String(port), QL_RUST_CRON_HANDOFF: 'node' };
    const CronService = base('./back/services/cron').default;
    const service = new CronService(console);
    const { withNextRun, previewSchedule } = base(
      './back/cron/queries/cronPreview',
    );
    const plain = (v) => JSON.parse(JSON.stringify(v));
    const baseline = await service.create({ ...payload });
    const ref = baseline.id;
    const lock = path.join(dir, 'config', 'crontab.list.scheduler.lock');
    const failStart = async (opts) => {
      const probe = spawn(binary, ['--http', db, '0'], {
        env: {
          ...process.env,
          QL_RUST_SCHEDULER: 'native',
          QL_RUST_CRON_IDS: 'all',
          ...opts,
        },
        stdio: ['ignore', 'ignore', 'inherit'],
        timeout: 12000,
      });
      const [code] = await once(probe, 'exit');
      assert.ok(code !== null && code !== 0, 'handoff must fail closed');
    };
    await t.test(
      'Refuse partial ownership, live Node jobs and invalid calendars before withdrawal',
      async () => {
        assert.equal(scheduleStacks.get(String(ref)).length, 2);
        await failStart({ ...handoff, QL_RUST_CRON_IDS: String(ref) });
        await sql(
          "INSERT INTO CronTriggers(id,cron_id,source,state,owner,observed_at,queued_at) VALUES('foreign',$1,'node','queued','node',10,10)",
          [ref],
        );
        await failStart(handoff);
        await sql("DELETE FROM CronTriggers WHERE id='foreign'");
        await task(20, { schedule: 'invalid' });
        await failStart(handoff);
        await CrontabModel.destroy({ where: { id: 20 } });
        assert.equal(scheduleStacks.get(String(ref)).length, 2);
      },
    );
    await t.test(
      'Failure after withdrawal returns the original timers before releasing the lock',
      async () => {
        await sql(
          "CREATE TRIGGER reject_install BEFORE INSERT ON CronPlanRules WHEN NEW.opened_by IS NULL BEGIN SELECT RAISE(ABORT,'reject native install'); END",
        );
        try {
          await failStart(handoff);
        } finally {
          await sql('DROP TRIGGER reject_install');
        }
        await assert.rejects(fs.stat(lock), { code: 'ENOENT' });
        assert.equal(scheduleStacks.get(String(ref)).length, 2);
        assert.deepEqual(await rules(ref), [rule, extra]);
      },
    );
    await t.test(
      'Withdraw real Node registrations over mTLS and fence definition writers',
      async () => {
        await start('all', handoff);
        assert.equal(scheduleStacks.size, 0);
        assert.ok((await fs.stat(lock)).isDirectory());
        assert.deepEqual(await rules(ref), [rule, extra]);
        await assert.rejects(
          base('proper-lockfile').lock(
            path.join(dir, 'config', 'crontab.list.scheduler'),
            { realpath: false, lockfilePath: lock, retries: 0 },
          ),
          (e) => e.code === 'ELOCKED',
        );
      },
    );
    let created;
    await t.test(
      'JWT and app scopes, unknown fields and invalid schedules fail without mutations',
      async () => {
        await api('POST', '', payload, 401, null);
        await api('POST', '', payload, 401, 'crons:read');
        await api('PUT', '/disable', [ref], 401, 'crons:read');
        await api('DELETE', '', [ref], 401, 'crons:read');
        for (const change of [
          { status: 0 },
          { pid: 9 },
          { schedule: 'not-a-rule' },
          { extra_schedules: [{ schedule: 'not-a-rule' }] },
          { max_queue_wait: 86401 },
          { allow_multiple_instances: 2 },
          { skip_if_pending: 3 },
          { log_name: '../x' },
          { log_name: '/tmp/not-allowed' },
        ])
          await api('POST', '', { ...payload, ...change }, 400);
        await api('POST', '', { ...payload, schedule: '@boot' }, 409);
        await fs.symlink(
          path.join(dir, 'config'),
          path.join(dir, 'log', 'link'),
        );
        await api('POST', '', { ...payload, log_name: 'link/nested' }, 400);
        await assert.rejects(fs.stat(path.join(dir, 'config', 'nested')), {
          code: 'ENOENT',
        });
        assert.equal(await CrontabModel.count(), 1);
      },
    );
    await t.test(
      'Create matches develop persisted defaults and registers primary and extra rules atomically',
      async () => {
        created = await api(
          'POST',
          '/',
          { ...payload, name: '计划 B' },
          200,
          'crons',
        );
        const normalize = ({
          id,
          timestamp,
          createdAt,
          updatedAt,
          recovery_from,
          ...rest
        }) => rest;
        assert.equal(created.name, '计划 B');
        assert.deepEqual(
          normalize({ ...created, name: payload.name }),
          normalize(plain(await row(ref))),
        );
        assert.deepEqual(created, plain(await row(created.id)));
        assert.equal(created.log_name, 'repo_foo');
        assert.ok(
          (
            await fs.stat(path.join(dir, 'log', created.log_name))
          ).isDirectory(),
        );
        assert.deepEqual(await rules(created.id), [rule, extra]);
        assert.equal(scheduleStacks.size, 0);
      },
    );
    await t.test(
      'Database uniqueness errors match develop without exposing constraint details',
      async () => {
        for (const method of ['POST', 'PUT']) {
          const response = await request(
            '/api/crons',
            method === 'POST' ? payload : { ...payload, id: created.id },
            token,
            null,
            method,
          );
          assert.equal(response.status, 409);
          assert.deepEqual(response.body, {
            code: 409,
            message:
              'Resource already exists; check for duplicate names or values',
          });
        }
        assert.equal(await CrontabModel.count(), 2);
        assert.equal((await row(created.id)).name, '计划 B');
        assert.deepEqual(await rules(created.id), [rule, extra]);
      },
    );
    await t.test(
      'Pin, unpin, add and remove labels, disable and re-enable keep run history intact',
      async () => {
        const id = created.id;
        await api('PUT', '/pin', [id, id]);
        assert.equal((await row(id)).isPinned, 1);
        await api('PUT', '/unpin', [id]);
        assert.equal((await row(id)).isPinned, 0);
        await api('POST', '/labels', {
          ids: [id],
          labels: ['base', 'new', 'new'],
        });
        await api(
          'DELETE',
          '/labels',
          { ids: [id], labels: ['base'] },
          200,
          'crons',
        );
        assert.deepEqual((await row(id)).labels, ['new']);
        await api('PUT', '/disable', [id]);
        assert.deepEqual(await rules(id), []);
        assert.equal((await get('/' + id)).nextRunTime, null);
        await api('PUT', '/enable', [String(id)]);
        assert.deepEqual(await rules(id), [rule, extra]);
        assert.ok((await row(id)).recovery_from > created.recovery_from);
      },
    );
    await t.test(
      'Compare list, detail, search, pagination, filters, visible queue state and previews with Node service',
      async () => {
        const id = created.id;
        await sql("UPDATE Crontabs SET log_path='x/test.log' WHERE id=$1", [
          id,
        ]);
        await sql(
          "INSERT INTO CronTriggers(id,cron_id,source,state,observed_at,queued_at) VALUES('view',$1,'manual','queued',10,10)",
          [id],
        );
        await api('PUT', '/disable', [ref]);
        try {
          for (const params of [
            {},
            {
              page: '1',
              size: '1',
              sorter: JSON.stringify({ field: 'id', type: 'desc' }),
            },
            { searchValue: 'label:new' },
            { searchValue: 'name:计划' },
            { filters: JSON.stringify({ status: [2] }) },
            { filters: JSON.stringify({ status: [3] }) },
            {
              queryString: JSON.stringify({
                filterRelation: 'or',
                filters: [
                  { property: 'labels', operation: 'Reg', value: 'new' },
                  { property: 'status', operation: 'Nin', value: [3] },
                ],
                sorts: [{ property: 'id', type: 'asc' }],
              }),
            },
          ]) {
            const expected = await service.crontabs(params, true);
            expected.data = expected.data.map(withNextRun);
            assert.deepEqual(
              await get('?' + new URLSearchParams(params), 'crons:read'),
              plain(expected),
            );
          }
          assert.deepEqual(
            await get('/' + id),
            plain(withNextRun(await service.getDb({ id }, true))),
          );
          assert.deepEqual(
            await get('/detail?log_path=x%2Ftest.log'),
            plain(await service.find({ log_path: 'x/test.log' })),
          );
          const preview = await get(
            '/preview?schedule=' + encodeURIComponent(rule),
            'crons:read',
          );
          assert.deepEqual(preview, {
            times: previewSchedule(rule, 3, Date.now()),
            timezone: 'UTC',
          });
          await api('GET', '/preview?schedule=oops', undefined, 400);
          await api(
            'GET',
            '?sorter=' +
              encodeURIComponent(
                JSON.stringify({
                  field: 'id; DROP TABLE Crontabs',
                  type: 'ASC',
                }),
              ),
            undefined,
            400,
          );
        } finally {
          await sql("DELETE FROM CronTriggers WHERE id='view'");
          await api('PUT', '/enable', [ref]);
        }
      },
    );
    await t.test(
      'Invalid disabled rule rolls back a mixed enable batch',
      async () => {
        await task(61, { schedule: 'invalid', isDisabled: 1 });
        await api('PUT', '/disable', [ref]);
        await api('PUT', '/enable', [ref, 61], 503);
        assert.equal((await row(ref)).isDisabled, 1);
        assert.equal((await row(61)).isDisabled, 1);
        assert.deepEqual(await rules(ref), []);
        await api('DELETE', '', [61]);
        await api('PUT', '/enable', [ref]);
      },
    );
    await t.test(
      'Aborted audit write rolls back database, registration and the entire batch',
      async () => {
        const before = plain(await row(ref));
        await sql(
          "CREATE TRIGGER reject_plan BEFORE UPDATE ON CronPlanRules WHEN OLD.until IS NULL BEGIN SELECT RAISE(ABORT,'test plan rollback'); END",
        );
        try {
          await api('PUT', '/disable', [ref, created.id], 503);
          await api(
            'PUT',
            '',
            { id: ref, command: 'broken', schedule: extra },
            503,
          );
        } finally {
          await sql('DROP TRIGGER reject_plan');
        }
        assert.deepEqual(plain(await row(ref)), before);
        assert.equal((await row(created.id)).isDisabled, 0);
        assert.deepEqual(await rules(ref), [rule, extra]);
        assert.equal((await health()).status, 200);
      },
    );
    await t.test(
      'Editing a queued task invalidates the old command, preserves the running owner and replaces live timers',
      async () => {
        const blocker = await api('POST', '', {
          command: 'hold',
          schedule: rule,
        });
        await block(blocker.id);
        try {
          const [first] = await api('PUT', '/run', [blocker.id]);
          await state(first.triggerId, 'running');
          const before = await row(blocker.id);
          const changed = await api('PUT', '', {
            id: blocker.id,
            command: 'new-command',
            schedule: extra,
          });
          assert.equal(changed.pid, before.pid);
          assert.equal(changed.status, before.status);
          assert.equal(changed.log_path, before.log_path);
          const [waiting] = await api('PUT', '/run', [created.id]);
          await state(waiting.triggerId, 'queued');
          await api('PUT', '', {
            id: created.id,
            command: 'task -l node repo/new.js',
            schedule: extra,
            extra_schedules: null,
            log_name: '',
          });
          assert.equal(
            (await state(waiting.triggerId, 'skipped')).reason,
            'changed',
          );
          assert.deepEqual(await rules(created.id), [extra]);
          await release(blocker.id);
          await until(
            async () => (await read(first.triggerId))?.finished_at,
            'running task settled',
          );
          assert.equal(
            (await lines()).some((x) => x.includes(waiting.triggerId)),
            false,
          );
        } finally {
          await release(blocker.id);
        }
        await api('DELETE', '', [blocker.id]);
      },
    );
    await t.test(
      'Create arms a real timer, disable and delete stop future dispatch',
      async () => {
        const live = await api('POST', '', {
          command: 'task probe',
          schedule: '* * * * * *',
        });
        const events = async () =>
          (await lines()).filter((x) => x.startsWith(live.id + ' '));
        await until(async () => (await events()).length, 'live timer');
        await sql(
          "CREATE TRIGGER reject_live BEFORE UPDATE ON CronPlanRules WHEN OLD.until IS NULL BEGIN SELECT RAISE(ABORT,'retain live timer'); END",
        );
        try {
          await api(
            'PUT',
            '',
            { id: live.id, command: 'never', schedule: rule },
            503,
          );
        } finally {
          await sql('DROP TRIGGER reject_live');
        }
        const before = (await events()).length;
        await until(
          async () => (await events()).length > before,
          'old timer still dispatches',
        );
        await api('PUT', '/disable', [live.id]);
        await sleep(300);
        const count = (await events()).length;
        await sleep(1200);
        assert.equal((await events()).length, count);
        await api('PUT', '/enable', [live.id]);
        await until(
          async () => (await events()).length > count,
          'reenabled timer',
        );
        await api('DELETE', '', [live.id]);
        assert.deepEqual(await rules(live.id), []);
      },
    );
    await t.test(
      'Guarded delete rejects stale script, command, subscription and revision atomically',
      async () => {
        const id = created.id;
        const value = await row(id);
        const guard = {
          id,
          command: value.command,
          script: 'repo/new.js',
          sub_id: 9,
          revision: value.recovery_from,
        };
        for (const bad of [
          { revision: created.recovery_from },
          { script: 'wrong' },
          { command: 'new-command' },
          { sub_id: null },
        ]) {
          await api('DELETE', '', [ref, { ...guard, ...bad }], 409);
          assert.ok(await row(ref));
          assert.ok(await row(id));
        }
        await api('DELETE', '', [guard], 200, 'crons');
        assert.equal(await row(id), undefined);
        assert.deepEqual(await rules(id), []);
      },
    );
    await t.test(
      'Graceful handback restores only the latest enabled definitions and releases the shared lease',
      async () => {
        await api('PUT', '', {
          id: ref,
          command: 'probe',
          schedule: extra,
          extra_schedules: null,
        });
        await stop();
        await assert.rejects(fs.stat(lock), { code: 'ENOENT' });
        assert.deepEqual([...scheduleStacks.keys()], [String(ref)]);
        assert.equal(scheduleStacks.get(String(ref)).length, 1);
        assert.deepEqual(await rules(ref), [extra]);
        await service.disabled([ref]);
        assert.equal(scheduleStacks.size, 0);
      },
    );
    await t.test(
      'Partial native scope rejects create and mixed writes and rechecks credentials after lock contention',
      async () => {
        await task(100);
        await start(String(ref));
        await api('POST', '', payload, 409);
        await api('PUT', '/enable', [ref, 100], 409);
        assert.equal((await row(ref)).isDisabled, 1);
        const writer = new DatabaseSync(db);
        writer.exec('BEGIN IMMEDIATE');
        try {
          const pending = api('PUT', '/pin', [ref], 401);
          await sleep(160);
          store('authInfo', { token: 'revoked' });
          writer.exec('ROLLBACK');
          await pending;
        } finally {
          writer.close();
          store('authInfo', { token });
        }
        assert.equal((await row(ref)).isPinned, 0);
        await stop();
      },
    );
  },
);
