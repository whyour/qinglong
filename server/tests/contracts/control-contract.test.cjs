// Run in an isolated Linux PID namespace, with the same develop checkout as
// timer-contract.test.cjs. No panel service or system scheduler is required.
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
  'Native panel scheduler using the develop execution schema',
  { timeout: 120000 },
  async (t) => {
    const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-control-'));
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
    let child, address;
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
    const started = (id) =>
      until(
        async () => (await lines()).find((line) => line.split(' ')[1] === id),
        'actual command ' + id,
      );
    const block = (id) => fs.writeFile(path.join(dir, 'block-' + id), '');
    const release = (id) =>
      fs.rm(path.join(dir, 'block-' + id), { force: true });
    const expiration = Math.floor(Date.now() / 1000) + 3600;
    const token = base('jsonwebtoken').sign({ exp: expiration }, secret, {
      algorithm: 'HS384',
    });
    cache.exec('CREATE TABLE keyv(key TEXT PRIMARY KEY,value TEXT)');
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
    const start = async (scope) => {
      child = spawn(binary, ['--http', db, '0'], {
        env: {
          ...process.env,
          QL_RUST_SCHEDULER: 'native',
          QL_RUST_CRON_IDS: scope,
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
    const run = async (id, app = false) => {
      const res = app
        ? await request('/open/crons/run', [id], 'crons')
        : await request('/api/crons/run', [id]);
      assert.equal(res.status, 200, JSON.stringify(res));
      assert.equal(res.body.data[0].state, 'queued');
      return res.body.data[0].triggerId;
    };
    const cancel = (ids, key) => request('/api/crons/stop', ids, token, key);
    const one = (id, n) =>
      request(
        '/api/crons/' + id + '/instances/' + n + '/stop',
        undefined,
        token,
        null,
        'POST',
      );
    const compare = (rows) =>
      rows.map(({ triggerId, ...x }) => {
        assert.match(triggerId, new RegExp('^[a-f0-9-]{36}-' + x.taskId + '$'));
        return x;
      });
    const ids = Array.from({ length: 20 }, (_, i) => i + 1).join(',');
    await task(1, { isDisabled: 1, log_name: 'nested/log' });
    await task(101);
    await start(ids);
    await t.test(
      'Health follows the native owner, session and app scopes isolate writes',
      async () => {
        for (const [route, auth] of [
          ['/api/crons/run', null],
          ['/open/crons/run', 'crons:read'],
          ['/open/crons/stop', 'crons:read'],
        ]) {
          assert.equal((await request(route, [1], auth)).status, 401);
        }
        assert.equal((await request('/api/crons/run', [])).status, 400);
        assert.equal((await request('/api/crons/run', [1, 101])).status, 409);
        assert.equal((await cancel([1], 'not-a-key')).status, 400);
        assert.equal((await sql('SELECT * FROM CronTriggers')).length, 0);
      },
    );
    await t.test(
      'Node and Rust accept the same disabled and repeated task IDs, manual logs bind to the original trigger',
      async () => {
        const { CronExecution } = base('./back/cron/execution/cronExecution');
        // Compare the actual submission transaction before either runtime starts a command.
        const reference = new CronExecution(console, {
          runSingle: async () => {},
        });
        const accepted = await reference.run([1, 1, 19]);
        await reference.stop([1]);
        const response = await request('/api/crons/run', [1, '1', 19]);
        assert.deepEqual(compare(response.body.data), compare(accepted));
        const id = response.body.data[0].triggerId;
        assert.equal(await started(id), '1 ' + id + ' true true');
        const result = await state(id, 'finished');
        assert.equal(result.source, 'manual');
        assert.equal(result.counted, 1);
        assert.match(result.log_path, /^nested\/log\/.+\.log$/);
        const text = await fs.readFile(
          path.join(dir, 'log', result.log_path),
          'utf8',
        );
        assert.match(text, /stdout for 1/);
        assert.match(text, /stderr for 1/);
        assert.equal(
          (await one(1, result.instance_id)).body.data.outcome,
          'ended',
        );
        assert.equal((await one(1, result.instance_id + 999)).status, 404);
      },
    );
    await t.test(
      'The live global budget protects a manual owner; a cancelled waiter never executes',
      async () => {
        await task(2);
        await task(3);
        await block(2);
        const first = await run(2, true);
        await started(first);
        const again = await request('/api/crons/run', [2]);
        assert.equal(again.body.data[0].reason, 'overlap');
        const waiting = await run(3);
        await until(
          async () => (await read(waiting)).queue_live_context,
          'global budget',
        );
        const key = randomUUID();
        assert.equal((await cancel([3], key)).status, 200);
        assert.equal((await read(waiting)).state, 'stopped');
        assert.equal((await cancel([3], key)).status, 200);
        assert.equal((await cancel([2], key)).status, 409);
        await release(2);
        await state(first, 'finished');
        assert.ok(!(await lines()).some((line) => line.includes(waiting)));
      },
    );
    await t.test(
      'A queued manual snapshot survives a crash, edited work and superseded submissions do not launch',
      async () => {
        for (const id of [4, 5, 6]) await task(id);
        await block(4);
        const first = await run(4);
        await started(first);
        const replaced = await run(5);
        const current = await run(5);
        const invalid = await run(6);
        await sql("UPDATE Crontabs SET command='fail' WHERE id=6");
        await state(invalid, 'skipped');
        await state(replaced, 'skipped');
        await stop('SIGKILL');
        await start(ids);
        assert.equal((await read(current)).state, 'queued');
        await release(4);
        await state(current, 'finished');
        assert.equal(
          (await lines()).filter((line) => line.includes(current)).length,
          1,
        );
        assert.ok(
          !(await lines()).some(
            (line) => line.includes(replaced) || line.includes(invalid),
          ),
        );
      },
    );
    await t.test(
      'A single-instance stop drains a detached, TERM-resistant child before releasing capacity',
      async () => {
        await task(7, { command: 'tree' });
        await task(8);
        const first = await run(7);
        await started(first);
        const pid = await until(
          async () =>
            Number(
              await fs
                .readFile(path.join(dir, 'descendant'), 'utf8')
                .catch(() => ''),
            ),
          'child PID',
        );
        const { instance_id: instance } = await read(first);
        const next = await run(8);
        const stopping = one(7, instance);
        await sleep(130);
        assert.equal((await read(next)).state, 'queued');
        const result = await stopping;
        assert.deepEqual(result.body, {
          code: 200,
          data: { outcome: 'stopped' },
          message: 'Instance stopped',
        });
        assert.equal((await read(first)).counted, 1);
        await assert.rejects(fs.stat('/proc/' + pid), { code: 'ENOENT' });
        assert.equal((await one(7, instance)).body.data.outcome, 'stopped');
        await state(next, 'finished');
      },
    );
    await t.test(
      'Batch retries preserve later work and never target foreign owners',
      async () => {
        await task(9);
        await block(9);
        const first = await run(9);
        await started(first);
        const key = randomUUID();
        assert.equal((await cancel([9, 9], key)).status, 200);
        await state(first, 'stopped');
        const second = await run(9);
        await started(second);
        assert.equal((await cancel([9], key)).status, 200);
        assert.equal((await read(second)).state, 'running');
        const row = await read(second);
        await sql(
          "UPDATE CronTriggers SET process_identity='different' WHERE id=$1",
          [second],
        );
        assert.equal((await one(9, row.instance_id)).status, 409);
        await sql(
          'UPDATE CronTriggers SET process_identity=command_identity WHERE id=$1',
          [second],
        );
        assert.equal(
          (await request('/open/crons/stop', [9], 'crons')).status,
          200,
        );
        await state(second, 'stopped');
        await release(9);
      },
    );
    await t.test(
      'Failure settlement, /dev/null, and rejection of a log directory symlink',
      async () => {
        await task(10, { command: 'fail', log_name: '/dev/null' });
        await task(11, { log_name: 'link' });
        await fs.symlink(dir, path.join(dir, 'log/link'));
        const failure = await state(await run(10), 'failed');
        assert.equal(failure.exit_code, 9);
        assert.equal(failure.log_path, '/dev/null');
        const skipped = await state(await run(11), 'skipped');
        assert.equal(skipped.reason, 'log_error');
        assert.ok(!(await lines()).some((line) => line.includes(skipped.id)));
      },
    );
    await t.test(
      'Stopping one of two live instances preserves the other PID, log, and permit',
      async () => {
        await sql('UPDATE Auths SET info=$1 WHERE type=$2', [
          JSON.stringify({ cronConcurrency: 2 }),
          'systemConfig',
        ]);
        await task(12, { allow_multiple_instances: 1 });
        await block(12);
        try {
          const first = await run(12);
          await started(first);
          const second = await run(12);
          await started(second);
          const a = await read(first),
            b = await read(second);
          assert.notEqual(a.log_path, b.log_path);
          const res = await request(
            '/open/crons/12/instances/' + b.instance_id + '/stop',
            undefined,
            'crons',
            null,
            'POST',
          );
          assert.equal(res.body.data.outcome, 'stopped');
          const active = (
            await sql('SELECT status,pid,log_path FROM Crontabs WHERE id=12')
          )[0];
          assert.equal(active.status, 0);
          assert.equal(active.log_path, a.log_path);
          assert.equal(active.pid, Number(a.command_identity.split(':')[1]));
          assert.equal((await read(first)).state, 'running');
          assert.equal(
            (
              await sql(
                'SELECT * FROM CronConcurrencyLeases WHERE trigger_id=$1',
                [first],
              )
            ).length,
            1,
          );
          await release(12);
          await state(first, 'finished');
        } finally {
          await release(12);
          await sql('UPDATE Auths SET info=$1 WHERE type=$2', [
            JSON.stringify({ cronConcurrency: 1 }),
            'systemConfig',
          ]);
        }
      },
    );
    await t.test(
      'SIGKILL after the stop transaction resumes the original cancellation, with no repeated run',
      async () => {
        await fs.rm(path.join(dir, 'descendant'), { force: true });
        await task(13, { command: 'tree' });
        const first = await run(13);
        await started(first);
        const pid = await until(
          async () =>
            Number(
              await fs
                .readFile(path.join(dir, 'descendant'), 'utf8')
                .catch(() => ''),
            ),
          'child before restart',
        );
        const key = randomUUID();
        const pending = cancel([13], key).catch(() => null);
        await until(
          async () => (await read(first)).stop_requested === 1,
          'committed stop',
        );
        await stop('SIGKILL');
        await pending;
        await start(ids);
        assert.equal((await cancel([13], key)).status, 200);
        assert.equal((await state(first, 'stopped')).counted, 1);
        await assert.rejects(fs.stat('/proc/' + pid), { code: 'ENOENT' });
        assert.equal(
          (await lines()).filter((line) => line.includes(first)).length,
          1,
        );
        await until(
          async () =>
            !(
              await sql('SELECT * FROM CronStopRequests WHERE cron_id=13')
            ).length,
          'stop record retired',
        );
      },
    );
    await t.test(
      'A mixed-owner batch rolls back cancellation of all preceding native waiters',
      async () => {
        await task(14);
        await task(15);
        await task(16);
        await block(14);
        const first = await run(14);
        await started(first);
        const next = await run(15);
        await sql(
          "INSERT INTO CronTriggers(id,cron_id,source,state,owner,observed_at,queued_at) VALUES('node-manual',16,'manual','queued','http',$1,$1)",
          [Date.now()],
        );
        try {
          assert.equal((await cancel([15, 16], randomUUID())).status, 409);
          assert.equal((await read(next)).state, 'queued');
          assert.equal((await read('node-manual')).state, 'queued');
        } finally {
          await sql("DELETE FROM CronTriggers WHERE id='node-manual'");
          await release(14);
        }
        await state(first, 'finished');
        await state(next, 'finished');
      },
    );
    await t.test(
      'Automatic plan refresh, invalid-plan readiness, correction and deletion without SIGHUP',
      async () => {
        await stop();
        await start('all');
        const count = async () =>
          (await lines()).filter((line) => line.startsWith('102 ')).length;
        await task(102, { schedule: '* * * * * *' });
        await until(async () => (await count()) >= 2, 'dynamic plan');
        await sql("UPDATE Crontabs SET schedule='invalid' WHERE id=102");
        await until(
          async () => (await health()).status === 503,
          'rejected plan',
        );
        const before = await count();
        await sleep(1200);
        assert.equal(await count(), before);
        await sql(
          "UPDATE Crontabs SET schedule='* * * * * *',isDisabled=1 WHERE id=102",
        );
        await until(
          async () => (await health()).status === 200,
          'healthy again',
        );
        await sleep(1250);
        assert.equal(await count(), before);
        await sql('UPDATE Crontabs SET isDisabled=0 WHERE id=102');
        await until(async () => (await count()) > before, 'reenabled plan');
        await sql('DELETE FROM Crontabs WHERE id=102');
        const deleted = await count();
        await sleep(1300);
        assert.equal(await count(), deleted);
        assert.equal(
          (await sql('SELECT * FROM CronConcurrencyWaiters')).length,
          0,
        );
        await stop();
      },
    );
  },
);
