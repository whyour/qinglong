// Run inside an isolated Linux test container. All callbacks use disposable task rows.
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
  'Native execution history, log reader and wrapper receipts against develop',
  { timeout: 120000 },
  async (t) => {
    const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-events-'));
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
      TZ: process.env.QL_TEST_ZONE || 'Asia/Shanghai',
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
    let child, address, server;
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
      if (server) await new Promise((resolve) => server.close(resolve));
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
    const health = async () => {
      const res = await fetch(address + '/api/health');
      return { status: res.status, body: await res.json() };
    };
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

    // Serve the unmodified develop router against the same disposable schema.
    base('./back/shared/i18n').setLang('en', false);
    const express = base('express');
    const app = express();
    app.use(express.json());
    const router = express.Router();
    base('./back/api/cron').default(router);
    app.use('/api', router);
    app.use(base('celebrate').errors());
    app.use((err, req, res, next) => {
      const status = err.status || 500;
      res.status(status).json({ code: status, message: err.message });
    });
    server = app.listen(0, '127.0.0.1');
    await once(server, 'listening');
    const origin = 'http://127.0.0.1:' + server.address().port;
    const http = async (url, route, body, auth = token, headers = {}) => {
      const res = await fetch(
        url +
          (auth?.startsWith('crons') ? '/open' : '/api') +
          '/crons/' +
          route,
        {
          method: body === undefined ? 'GET' : 'PUT',
          headers: {
            ...(auth ? { authorization: 'Bearer ' + auth } : {}),
            ...(body ? { 'content-type': 'application/json' } : {}),
            ...headers,
          },
          body: body === undefined ? undefined : JSON.stringify(body),
          signal: AbortSignal.timeout(12000),
        },
      );
      const raw = await res.text();
      const result = raw ? JSON.parse(raw) : null;
      if (url === address)
        require('./observe-cron.cjs')(
          res,
          body === undefined ? 'GET' : 'PUT',
          result,
        );
      return { status: res.status, body: result };
    };
    const get = async (route, auth = token) => {
      const expected = await http(origin, route);
      const actual = await http(address, route, undefined, auth);
      assert.equal(
        expected.status,
        200,
        route + ' ' + JSON.stringify(expected),
      );
      assert.deepEqual(actual, expected);
      return actual.body;
    };
    const post = async (
      body,
      expected = 200,
      auth = token,
      headers = {},
      url = address,
    ) => {
      const result = await http(url, 'status', body, auth, headers);
      assert.equal(result.status, expected, JSON.stringify(result));
      if (expected === 200) assert.deepEqual(result.body, { code: 200 });
      return result.body;
    };
    const trigger = async (id, cron, state, observed, fields = {}) => {
      const values = {
        id,
        cron_id: cron,
        source: 'client',
        state,
        observed_at: observed,
        ...fields,
      };
      await sql(
        'INSERT INTO CronTriggers (' +
          Object.keys(values).join(',') +
          ') VALUES (' +
          Object.keys(values)
            .map((_, i) => '$' + (i + 1))
            .join(',') +
          ')',
        Object.values(values),
      );
    };
    const instance = async (id, task, start, log, code = 0) => {
      await sql(
        'INSERT INTO RunningInstances(id,cron_id,pid,log_path,started_at,finished_at,exit_code,status,createdAt,updatedAt) VALUES($1,$2,4000,$3,$4,$4+1,$5,1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)',
        [id, task, log, start, code],
      );
    };
    const one = async (statement, ...args) => (await sql(statement, args))[0];
    const tab = (id) =>
      one(
        'SELECT status,pid,log_path,last_execution_time,last_running_time,last_instance_id FROM Crontabs WHERE id=$1',
        id,
      );
    const stats = (id) =>
      one(
        'SELECT date,run_count,success_count,fail_count,total_time,max_time FROM CrontabStats WHERE ref_id=$1',
        id,
      );
    const sec = Math.floor(Date.now() / 1000) - 100;
    const at = sec * 1000;
    const end = at + 3750;
    const stamp = { 'X-QL-Finished-At': String(end) };
    const log = 'runs/test.log';
    const alt = 'runs/other.log';
    const left = path.join(dir, 'log', log);
    await fs.mkdir(path.dirname(left));
    await fs.writeFile(left, 'a你b🙂\nlast line\n');
    await sleep(22);
    await fs.writeFile(path.join(dir, 'log', alt), 'another execution');
    for (let id = 1; id <= 16; id++)
      await task(id, {
        log_path: id === 1 ? log : '',
        allow_multiple_instances: id === 1 ? 1 : 0,
      });
    await start(Array.from({ length: 15 }, (_, i) => i + 1).join(','));
    await t.test(
      'Protected routes require a session, crons:read never writes and mixed batches are rejected',
      async () => {
        for (const path of [
          'instances',
          'triggers',
          'daily-results',
          'log',
          'logs',
        ]) {
          assert.equal(
            (await http(address, '1/' + path, undefined, null)).status,
            401,
          );
          assert.equal(
            (await http(address, '1/' + path, undefined, 'crons:read')).status,
            200,
          );
        }
        await post({ ids: [1], status: '3' }, 401, 'crons:read');
        await post({ ids: [1, 16], status: '3' }, 409);
        assert.equal((await tab(1)).status, 1);
        await post(
          {
            ids: [15],
            status: '3',
            pid: '921',
            last_execution_time: sec,
            log_path: 'runs/queue.log',
          },
          200,
          'crons',
        );
        assert.equal((await tab(15)).status, 3);
      },
    );
    await t.test(
      'Instance full results, optional pagination, stable IDs and provisional exits match develop',
      async () => {
        for (const [id, s] of [
          [11, 4],
          [12, 3],
          [13, 3],
          [14, 1],
        ])
          await instance(id, 1, sec + s, id === 14 ? alt : log);
        await instance(15, 2, sec, alt);
        await trigger('a', 1, 'unknown', at, {
          reason: 'restart',
          finished_at: at + 2,
          instance_id: 11,
          exit_code: 9,
          log_path: log,
        });
        await trigger('b', 1, 'unknown', at, {
          exit_pending: 1,
          finished_at: at + 4,
          instance_id: 12,
          exit_code: 2,
        });
        const all = await get('1/instances?limit=0&before=bogus&ids=bad');
        assert.deepEqual(
          all.data.map((x) => x.id),
          [11, 13, 12, 14],
        );
        assert.equal(all.data[0].finished_at, null);
        assert.equal(all.data[2].exit_code, null);
        await get('1.0/instances?paged=true&limit=2.0');
        await get('0/instances');
        await get('1.0/triggers?limit=1.0');
        await get('1.0/daily-results');
        const page = await get('1/instances?paged=true&limit=2', 'crons:read');
        assert.equal(page.next, 13);
        assert.equal(
          (await get('1/instances?paged=true&before=13&limit=2')).next,
          null,
        );
        assert.deepEqual(
          (await get('1/instances?paged=true&ids=14,11,15')).data.map(
            (x) => x.id,
          ),
          [14, 11],
        );
      },
    );
    await t.test(
      'History keyset ties, visible ID lookup, queue waits and unresolved evidence match develop',
      async () => {
        await trigger('c', 1, 'queued', at + 2, {
          queued_at: at,
          dequeued_at: at + 321,
          queue_context: '{"name":"wait"}',
        });
        await trigger('d', 1, 'finished', at + 2, {
          started_at: at,
          finished_at: end,
          exit_code: 0,
          log_path: alt,
        });
        await trigger('foreign', 2, 'finished', at + 1, { log_path: alt });
        const page = await get('1/triggers?limit=1&offset=0');
        assert.equal(page.data[0].id, 'd');
        const next = await get(
          '1/triggers?limit=2&beforeTime=' +
            (at + 2) +
            '&beforeId=d&withQueueWait=true',
          'crons:read',
        );
        assert.equal(next.data[0].queue_wait_ms, 321);
        assert.equal(next.data[1].reason, 'exit_pending');
        await sql(
          "INSERT INTO CronExitObservations(trigger_id,outcome,finished_at) VALUES('b','0',$1),('b','2',$1)",
          [end],
        );
        const filtered = await get('1/triggers?ids=foreign&ids=b&ids=a');
        assert.equal(filtered.data.length, 2);
        assert.equal(
          filtered.data.find((x) => x.id === 'b').reason,
          'exit_conflict',
        );
        await get('1/triggers?ids=b');
        await get('1/triggers?offset=2&limit=26');
      },
    );
    await t.test(
      'Invalid cursors, receipt identities, mismatched filters and unsafe paths are rejected',
      async () => {
        for (const route of [
          '1/triggers?beforeId=x',
          '1/triggers?beforeTime=3',
          '1/triggers?limit=27',
          '1/triggers?offset=-1',
          '1/triggers?offset=0&ids=x',
          '1/instances?paged=true&limit=101',
          '1/instances?paged=true&ids=12&before=5',
          '1/log?limit=0',
          '1/log?cursor=nope',
          '1/log?instanceId=0',
        ]) {
          assert.equal((await http(origin, route)).status, 400, route);
          assert.equal((await http(address, route)).status, 400, route);
        }
        for (const invalid of [
          { trigger_id: '../file' },
          { execution_id: 'client-123' },
          { trigger_id: 'a', execution_id: 'client-' + randomUUID() },
          { pid: 10 },
          { status: 1 },
          { log_path: '../outside' },
        ]) {
          await post({ ids: [1], status: '1', ...invalid }, 400);
          await post(
            { ids: [1], status: '1', ...invalid },
            400,
            token,
            {},
            origin,
          );
        }
      },
    );
    await t.test(
      'Instance selection wins only after validating both log selectors',
      async () => {
        for (const bad of ['', 'x'.repeat(257), 'a&triggerId=b']) {
          const route = '1/log?instanceId=14&triggerId=' + bad;
          assert.equal((await http(origin, route)).status, 400);
          assert.equal((await http(address, route)).status, 400);
        }
        assert.equal(
          (await get('1/log?triggerId=missing&instanceId=14.0')).data,
          'another execution',
        );
      },
    );
    await t.test(
      'Queued and running log selection never discloses a previous or sibling execution',
      async () => {
        const queued = await get('1/log');
        assert.equal(queued.data, '');
        assert.equal(queued.triggerId, 'c');
        await trigger('current', 1, 'running', at + 3, {
          started_at: at + 3,
          owner: 'fixture',
        });
        const pending = await get('1/log');
        assert.equal(pending.triggerId, 'current');
        assert.equal(pending.data, 'Running...');
        await sql("UPDATE CronTriggers SET log_path=$1 WHERE id='current'", [
          log,
        ]);
        await get('1/log', 'crons:read');
        await get('1/log?triggerId=d');
        assert.equal(
          (await get('1/log?triggerId=foreign')).logStatus,
          'notFound',
        );
        assert.equal((await get('1/log?instanceId=15')).logStatus, 'notFound');
        assert.equal(
          (await get('1/log?triggerId=missing&instanceId=14')).data,
          'another execution',
        );
        await sql(
          "UPDATE CronTriggers SET state='finished',finished_at=$1 WHERE id='current'",
          [end],
        );
        await sql("UPDATE CronTriggers SET state='skipped' WHERE id='c'");
        await sql("UPDATE Crontabs SET log_name='/dev/null' WHERE id=3");
        assert.equal((await get('3/log')).logStatus, 'ignored');
        await get('3/logs');
      },
    );
    await t.test(
      'UTF-8 byte offsets and cursors resume across listeners, reset after rewrite and follow path changes',
      async () => {
        const prefix = '1/log?triggerId=a&follow=true&limit=5&offset=0';
        const first = await get(prefix);
        const next =
          '1/log?triggerId=a&follow=true&limit=5&offset=' +
          first.nextOffset +
          '&cursor=' +
          first.cursor;
        const second = await get(next);
        assert.equal(second.reset, false);
        await fs.writeFile(left, 'replaced content and tail\n');
        assert.equal((await get(next)).reset, true);
        await get(next + '&previousPath=old.log');
        await get('1/log?triggerId=a&offset=3&limit=6&previousPath=old.log');
        const files = await get('1/logs');
        assert.deepEqual(
          files.data.map((x) => x.filename),
          ['other.log', 'test.log'],
        );
      },
    );
    await t.test(
      'Log and receipt paths cannot escape through a stored symlink',
      async () => {
        await fs.symlink(
          path.join(dir, 'config'),
          path.join(dir, 'log', 'out'),
        );
        await fs.writeFile(
          path.join(dir, 'config', 'private'),
          'must not leak',
        );
        await sql("UPDATE Crontabs SET log_path='out/private' WHERE id=4");
        for (const path of ['4/log', '4/logs']) {
          assert.equal((await http(origin, path)).status, 400);
          assert.equal((await http(address, path)).status, 400);
        }
        await post(
          {
            ids: [4],
            status: '0',
            trigger_id: 'echo',
            log_path: 'out/private',
          },
          400,
        );
        assert.equal(await read('echo'), undefined);
      },
    );
    await t.test(
      'Seven local calendar days distinguish actual exits, bookings, spawn failures and legacy ambiguity',
      async () => {
        const date = new Date();
        date.setHours(0, 0, 0, 0);
        date.setDate(date.getDate() - 6);
        const first = date.valueOf();
        for (const [id, finish] of [
          ['old', first - 1],
          ['edge', first],
          ['new', first + 5000],
        ]) {
          await trigger(
            id,
            5,
            id === 'new' ? 'failed' : 'finished',
            finish - 500,
            {
              started_at: finish - 500,
              finished_at: finish,
              exit_code: id === 'new' ? 3 : 0,
            },
          );
        }
        await trigger('spawn', 5, 'failed', at, {
          started_at: at,
          finished_at: end,
          reason: 'spawn',
          exit_code: 1,
        });
        await trigger('unconfirmed', 5, 'failed', at, {
          source: 'legacy',
          started_at: at,
          finished_at: end,
          exit_code: null,
        });
        await sql(
          "INSERT INTO CrontabStats(ref_id,date,run_count,success_count,fail_count,untimed_count,createdAt,updatedAt) VALUES(5,date($1/1000,'unixepoch','localtime'),4,1,2,1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
          [first],
        );
        const result = await get('5/daily-results', 'crons:read');
        assert.equal(result.data.length, 1);
        assert.deepEqual(
          { ...result.data[0], day: undefined },
          {
            day: undefined,
            exitSuccess: 1,
            exitFail: 1,
            bookedSuccess: 1,
            bookedFail: 2,
            supplement: 1,
          },
        );
        await get('2/daily-results');
      },
    );

    const cli = (id, key, fields = {}) => ({
      ids: [id],
      status: '0',
      pid: String(process.pid),
      execution_id: key,
      log_path: log,
      last_execution_time: sec,
      ...fields,
    });
    const compareRuns = async (a, b) => {
      const summary = async (id) => {
        const { last_instance_id, ...row } = await tab(id);
        const events = await sql(
          'SELECT source,state,reason,started_at,finished_at,exit_code,log_path,counted,process_identity FROM CronTriggers WHERE cron_id=$1 ORDER BY started_at',
          [id],
        );
        const runs = await sql(
          'SELECT status,pid,log_path,started_at,finished_at,exit_code FROM RunningInstances WHERE cron_id=$1 ORDER BY id',
          [id],
        );
        return { summary: row, events, runs, stats: await stats(id) };
      };
      assert.deepEqual(await summary(a), await summary(b));
    };
    await t.test(
      'Identified CLI receipts match Node, including duplicate starts and conflicting terminal retries',
      async () => {
        for (const [id, url] of [
          [6, address],
          [7, origin],
        ]) {
          const key = 'client-' + randomUUID();
          const initial = cli(id, key);
          const done = {
            ...initial,
            status: '1',
            last_running_time: 2,
            exit_code: 0,
          };
          for (const body of [
            initial,
            initial,
            done,
            done,
            { ...done, exit_code: 7 },
            initial,
          ]) {
            await post(body, 200, token, stamp, url);
          }
          assert.equal((await read(key)).finished_at, end);
          assert.equal((await stats(id)).run_count, 1);
          assert.equal((await stats(id)).total_time, 2000);
          assert.equal((await tab(id)).status, 1);
          await get(id + '/daily-results');
        }
        await compareRuns(6, 7);
      },
    );
    await t.test(
      'Out-of-order system CLI terminal callbacks never re-publish a stale PID',
      async () => {
        for (const [id, url] of [
          [8, address],
          [9, origin],
        ]) {
          const key = 'legacy-system:12:' + randomUUID();
          const initial = cli(id, key);
          for (const b of [
            { ...initial, status: '1', last_running_time: 3, exit_code: 9 },
            initial,
          ]) {
            await post(b, 200, token, stamp, url);
          }
          const row = await read(
            key.replace('legacy-system:', 'system-cli-').replace(':', '-'),
          );
          assert.equal(row.source, 'system');
          assert.equal(row.state, 'failed');
          assert.equal((await tab(id)).status, 1);
          assert.equal((await stats(id)).fail_count, 1);
        }
        await compareRuns(8, 9);
      },
    );
    await t.test(
      'Legacy PID, start time and log tuple settles once and ignores late starts',
      async () => {
        const legacy = (id) => ({
          ids: [id],
          pid: String(process.pid),
          log_path: alt,
          last_execution_time: Math.floor(Date.now() / 1000),
        });
        const current = legacy(10).last_execution_time;
        for (const [id, url] of [
          [10, address],
          [11, origin],
        ]) {
          const initial = {
            ...legacy(id),
            last_execution_time: current,
            status: '0',
          };
          const final = {
            ...initial,
            status: '1',
            last_running_time: 2,
            exit_code: 5,
          };
          for (const body of [initial, initial, final, final, initial])
            await post(body, 200, token, {}, url);
          const rows = await sql(
            'SELECT source,id,state,exit_code,counted FROM CronTriggers WHERE cron_id=$1',
            [id],
          );
          assert.equal(rows.length, 1);
          assert.match(rows[0].id, /^legacy-[0-9a-f]{64}$/);
          assert.equal(rows[0].source, 'legacy');
          assert.equal(rows[0].state, 'failed');
          assert.equal(rows[0].exit_code, 5);
          assert.equal(rows[0].counted, 1);
          assert.equal((await stats(id)).total_time, 2000);
          assert.equal((await stats(id)).run_count, 1);
          assert.equal((await tab(id)).status, 1);
          await get(id + '/daily-results');
        }
        assert.deepEqual(await stats(10), await stats(11));
      },
    );
    await t.test(
      'An unknown receipt can be corrected without overwriting a newer active sibling',
      async () => {
        const key = 'client-' + randomUUID(),
          newer = 'client-' + randomUUID();
        const old = cli(12, key, { status: '1' });
        await post(old);
        assert.equal((await read(key)).state, 'unknown');
        const active = cli(12, newer, {
          last_execution_time: sec + 10,
          log_path: alt,
        });
        await post(active);
        await post(
          { ...old, exit_code: 0, last_running_time: 3 },
          200,
          token,
          stamp,
        );
        assert.equal((await read(key)).state, 'finished');
        assert.equal((await tab(12)).status, 0);
        assert.equal((await tab(12)).log_path, alt);
        assert.equal((await tab(12)).last_execution_time, sec + 10);
        await post({
          ...active,
          status: '1',
          trigger_stopped: true,
          exit_code: 137,
          last_running_time: 2,
        });
        assert.equal((await read(newer)).state, 'stopped');
        assert.equal((await stats(12)).run_count, 2);
        assert.equal((await stats(12)).success_count, 1);
        assert.equal((await stats(12)).fail_count, 0);
      },
    );
    await t.test(
      'Injected statistic failure rolls back trigger, instance and summary then retry commits exactly once',
      async () => {
        const key = 'client-' + randomUUID();
        const active = cli(13, key);
        await post(active);
        const before = await tab(13);
        const done = {
          ...active,
          status: '1',
          exit_code: 0,
          last_running_time: 3,
        };
        await sql(
          "CREATE TRIGGER fail_credit BEFORE INSERT ON CrontabStats WHEN NEW.ref_id=13 BEGIN SELECT RAISE(ABORT,'rollback credit'); END",
        );
        try {
          await post(done, 503, token, stamp);
        } finally {
          await sql('DROP TRIGGER fail_credit');
        }
        assert.deepEqual(await tab(13), before);
        assert.equal((await read(key)).state, 'running');
        assert.equal(await stats(13), undefined);
        assert.equal((await get('13/instances')).data[0].status, 0);
        await Promise.all([
          post(done, 200, token, stamp),
          post(done, 200, 'crons', stamp),
        ]);
        assert.equal((await stats(13)).run_count, 1);
        await stop('SIGKILL');
        await start(Array.from({ length: 15 }, (_, i) => i + 1).join(','));
        await post(done, 200, token, stamp);
        assert.equal((await stats(13)).run_count, 1);
      },
    );
    await t.test(
      'A wrapper cannot finish a supervised task or claim another task’s instance',
      async () => {
        await block(14);
        try {
          const result = await http(address, 'run', [14]);
          const id = result.body.data[0].triggerId;
          const original = await state(id, 'running');
          const before = await tab(14);
          const forged = {
            ids: [14],
            status: '1',
            trigger_id: id,
            last_execution_time: sec,
            exit_code: 7,
            last_running_time: 5,
            log_path: 'wrong.log',
          };
          await post(forged, 200, 'crons');
          await post({ ...forged, ids: [3] });
          assert.equal((await read(id)).state, 'running');
          assert.deepEqual(await tab(14), before);
          assert.equal(await stats(14), undefined);
          assert.equal(
            (await get('3/log?instanceId=' + original.instance_id)).logStatus,
            'notFound',
          );
          await release(14);
          const row = await state(id, 'finished');
          assert.equal(row.exit_code, 0);
          assert.equal(row.counted, 1);
          assert.equal((await stats(14)).run_count, 1);
          assert.equal(
            (await get('14/log?triggerId=' + id)).logStatus,
            'completed',
          );
        } finally {
          await release(14);
        }
      },
    );
    await t.test(
      'Expired histories and ambiguous legacy PID matches stay unclaimed',
      async () => {
        const key = 'client-' + randomUUID();
        await sql(
          'INSERT OR REPLACE INTO CronHistoryRetention(id,cutoff) VALUES(1,$1)',
          [at + 6000],
        );
        try {
          await post(cli(4, key));
          await post(
            cli(4, key, { status: '1', exit_code: 0 }),
            200,
            token,
            stamp,
          );
          assert.equal(await read(key), undefined);
          await instance(300, 4, sec + 10, log);
          await instance(301, 4, sec + 10, log);
          await post({
            ids: [4],
            status: '1',
            pid: '4000',
            last_execution_time: sec + 10,
            log_path: log,
            exit_code: 0,
          });
          assert.equal(
            (await sql('SELECT id FROM CronTriggers WHERE cron_id=4')).length,
            0,
          );
        } finally {
          await sql('DELETE FROM CronHistoryRetention WHERE id=1');
        }
      },
    );
    await stop();
  },
);
