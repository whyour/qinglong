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
  'Task view mutations and crontab imports against develop',
  { timeout: 180000 },
  async (t) => {
    const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-views-'));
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
      path.join(dir, 'bin/crontab'),
      [
        '#!/bin/sh',
        'test "$1" = -l || exit 45',
        'echo listed >> "$QL_DIR/reads"',
        'if test -f "$QL_DIR/broken"; then echo failure >&2; exit 1; fi',
        'if test -f "$QL_DIR/empty"; then echo "no crontab for fixture" >&2; exit 1; fi',
        'while test -f "$QL_DIR/hold";do sleep 0.02;done',
        'cat "$QL_DIR/input"',
        '',
      ].join('\n'),
      { mode: 0o700 },
    );
    await fs.writeFile(
      path.join(dir, 'bin/task'),
      '#!/bin/sh\necho "$ID" >> "$QL_DIR/fired"\n',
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
    let child, address, grpc, server;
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
      server?.close();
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

    base('./back/shared/i18n').setLang('en', false);
    const { GrpcServerService } = base('./back/services/grpc');
    grpc = new GrpcServerService();
    base('./back/config').default.grpcPort = await grpc.initialize();
    const client = base('./back/schedule/client').default;
    client.readiness.configure(async () => {});
    assert.equal(await client.readiness.recover(), true);
    const express = base('express');
    const app = express();
    app.use(express.json());
    const router = express.Router();
    base('./back/api/cron').default(router);
    app.use('/api', router);
    app.use(base('celebrate').errors());
    app.use(base('./back/middlewares/uniqueConstraintError').default);
    app.use((err, req, res, next) => {
      const status = err.status || 500;
      res.status(status).json({
        code: status,
        message: status >= 500 ? 'Unknown error' : err.message,
      });
    });
    server = app.listen(0, '127.0.0.1');
    await once(server, 'listening');
    const origin = 'http://127.0.0.1:' + server.address().port;
    const call = async (url, method, route, body, auth = token) => {
      const response = await fetch(
        url +
          (auth?.startsWith('crons') ? '/open' : '/api') +
          '/crons/' +
          route,
        {
          method,
          headers: {
            'content-type': 'application/json',
            ...(auth ? { authorization: 'Bearer ' + auth } : {}),
          },
          body: body === undefined ? undefined : JSON.stringify(body),
          signal: AbortSignal.timeout(12000),
        },
      );
      const raw = await response.text();
      const result = raw ? JSON.parse(raw) : null;
      if (url === address)
        require('./observe-cron.cjs')(response, method, result);
      return { status: response.status, body: result };
    };
    const rust = async (method, route, body, auth = token, status = 200) => {
      const result = await call(address, method, route, body, auth);
      assert.equal(
        result.status,
        status,
        method + ' ' + route + ': ' + JSON.stringify(result),
      );
      if (status === 200 && method !== 'HEAD')
        assert.equal(result.body.code, 200);
      return result.body;
    };
    const local = (file) => path.join(dir, file);
    const source = (text) => fs.writeFile(local('input'), text);
    const reads = async () =>
      (await fs.readFile(local('reads'), 'utf8').catch(() => ''))
        .split('\n')
        .filter(Boolean).length;
    const crons = () => sql('SELECT * FROM Crontabs ORDER BY command');
    const rules = () =>
      sql(
        'SELECT cron_id,schedule FROM CronPlanRules WHERE until IS NULL ORDER BY cron_id,rule_index',
      );
    const enabledRules = async () =>
      (await rules()).map((row) => row.schedule).sort();
    const seed = async () =>
      CrontabModel.create({
        id: 1,
        command: 'task kept.js',
        name: 'keep me',
        schedule: '0 4 1 1 *',
        isDisabled: 1,
        saved: true,
        status: 1,
        labels: ['fixture'],
        log_name: 'existing',
        recovery_from: 1,
        extra_schedules: [{ schedule: '0 1 1 1 *' }],
        isPinned: 1,
        max_queue_wait: 30,
      });
    const normalizeTasks = (rows) =>
      rows.map(
        ({
          id,
          createdAt,
          updatedAt,
          timestamp,
          recovery_from,
          name,
          ...row
        }) => {
          assert.ok(recovery_from > 1);
          assert.equal(row.saved, 1);
          if (row.command !== 'task kept.js')
            assert.match(name, /^\d{13}_\d+$/);
          return { ...row, name: name.replace(/^\d{13}_/, 'time_') };
        },
      );
    const data = [
      '# a comment',
      'SHELL=/bin/sh',
      '0 4 1 1 * task kept.js',
      '61 99 32 13 * task invalid.js',
      '0 2 3 1 *\t\ttask scripts/alpha.js  --msg "你好"  ',
      '@yearly task beta.js',
      '@reboot task unsupported.js',
      ' # no leading schedule',
      '',
    ].join('\n');
    const expectedRules = ['0 2 3 1 *', '@yearly'];
    let reference;
    await t.test(
      'Develop imports the fixture via real Express, scheduler RPC and disposable crontab -l',
      async () => {
        await seed();
        await source(data);
        assert.deepEqual(await call(origin, 'GET', 'import'), {
          status: 200,
          body: { code: 200 },
        });
        const imported = await until(async () => {
          const rows = await crons();
          return (
            rows.length === 3 &&
            rows.every((r) => r.saved && r.recovery_from > 1) &&
            rows
          );
        }, 'develop import');
        assert.equal(await reads(), 1);
        assert.equal(scheduleStacks.size, 2);
        reference = normalizeTasks(imported);
        assert.equal(
          reference.find((r) => r.command === 'task kept.js').name,
          'keep me',
        );
        await client.addCron([], true);
        assert.equal(scheduleStacks.size, 0);
        await sql('DELETE FROM Crontabs');
        await sql("DELETE FROM sqlite_sequence WHERE name='Crontabs'");
      },
    );
    await seed();
    await start('all');
    const payload = {
      name: '个人 A',
      filters: [{ property: 'command', operation: 'Cont', value: 'task' }],
      sorts: [{ type: 'ASC', value: 'name' }],
      filterRelation: 'or',
    };
    const actions = [
      ['POST', 'views', payload],
      ['PUT', 'views', { ...payload, id: 1 }],
      ['DELETE', 'views', [1]],
      ['PUT', 'views/move', { id: 1, fromIndex: 1, toIndex: 0 }],
      ['PUT', 'views/disable', [1]],
      ['PUT', 'views/enable', [1]],
      ['GET', 'import'],
    ];
    await t.test(
      'Sessions and application scopes protect all seven methods including GET import and HEAD',
      async () => {
        const count = await reads();
        for (const [method, route, body] of actions) {
          await rust(method, route, body, null, 401);
          await rust(method, route + '/', body, 'crons:read', 401);
        }
        await rust('HEAD', 'import', undefined, 'crons:read', 401);
        await rust('HEAD', 'import', undefined, 'crons');
        await rust('HEAD', 'import/', undefined, token);
        await rust('GET', 'views', undefined, 'crons:read');
        assert.equal(await reads(), count);
        assert.equal((await crons()).length, 1);
      },
    );
    await t.test(
      'Five-field rules, aliases, whitespace, invalid lines and retained metadata match develop',
      async () => {
        assert.deepEqual(await rust('GET', 'import'), { code: 200 });
        assert.deepEqual(normalizeTasks(await crons()), reference);
        assert.deepEqual(await enabledRules(), expectedRules);
        assert.equal(scheduleStacks.size, 0);
      },
    );
    await t.test(
      'Repeated and simultaneous imports reuse identities, names and active rules',
      async () => {
        const before = await crons();
        await source(data + '@yearly task beta.js\n');
        await Promise.all([
          rust('GET', 'import/', undefined, 'crons'),
          rust('GET', 'import'),
        ]);
        const after = await crons();
        assert.deepEqual(normalizeTasks(after), reference);
        assert.deepEqual(
          after.map((x) => x.id),
          before.map((x) => x.id),
        );
        assert.ok(
          after.every((r, i) => r.recovery_from > before[i].recovery_from),
        );
        assert.deepEqual(await enabledRules(), expectedRules);
      },
    );
    await t.test(
      'Empty crontab, missing user file, broken reader and oversized input cannot truncate the schedule',
      async () => {
        const before = await crons();
        await source('');
        await rust('GET', 'import');
        await fs.writeFile(local('empty'), '');
        await rust('GET', 'import');
        await fs.unlink(local('empty'));
        await fs.writeFile(local('broken'), '');
        await rust('GET', 'import', undefined, token, 503);
        await fs.unlink(local('broken'));
        await source('#'.repeat(1024 * 1024 + 1));
        await rust('GET', 'import', undefined, token, 503);
        assert.deepEqual(await crons(), before);
        assert.deepEqual(await enabledRules(), expectedRules);
      },
    );
    await t.test(
      'Revocation while the reader is blocked prevents any task write',
      async () => {
        await source('0 0 4 1 * task blocked.js\n');
        const count = await reads();
        await fs.writeFile(local('hold'), '');
        const pending = rust('GET', 'import', undefined, 'crons', 401);
        try {
          await until(async () => (await reads()) > count, 'reader');
          store('apps', []);
          await fs.unlink(local('hold'));
          await pending;
          assert.equal((await crons()).length, 3);
        } finally {
          await fs.rm(local('hold'), { force: true });
          store(
            'apps',
            ['crons', 'crons:read'].map((scope) => ({
              scopes: [scope],
              tokens: [{ value: scope, expiration }],
            })),
          );
        }
      },
    );
    await t.test(
      'Failure on a later import row rolls back all tasks and the timer snapshot',
      async () => {
        const before = await crons();
        const original = await rules();
        await source('0 0 7 1 * task bad.js\n0 0 8 1 * task good.js\n');
        await sql(
          "CREATE TRIGGER reject_import BEFORE INSERT ON Crontabs WHEN NEW.command='task bad.js' BEGIN SELECT RAISE(ABORT,'fixture import'); END",
        );
        try {
          await rust('GET', 'import', undefined, token, 503);
        } finally {
          await sql('DROP TRIGGER reject_import');
        }
        assert.deepEqual(await crons(), before);
        assert.deepEqual(await rules(), original);
      },
    );

    const resetViews = async () => {
      await sql('DELETE FROM CrontabViews');
      await sql("DELETE FROM sqlite_sequence WHERE name='CrontabViews'");
    };
    const flat = (response) =>
      JSON.parse(
        JSON.stringify(response, (k, v) => {
          if (k !== 'createdAt' && k !== 'updatedAt') return v;
          assert.match(v, /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$/);
          return '<ISO>';
        }),
      );
    const replay = async (steps, seedViews = async () => {}) => {
      const before = await crons();
      const timers = await rules();
      const run = async (url) => {
        await resetViews();
        await seedViews();
        const snapshots = [];
        for (const [method, route, body, status = 200] of steps) {
          const response = await call(
            url,
            method,
            route,
            body,
            url === origin ? token : 'crons',
          );
          assert.equal(
            response.status,
            status,
            JSON.stringify({ method, route, response }),
          );
          const list = await call(url, 'GET', 'views');
          assert.equal(list.status, 200);
          snapshots.push({
            response: flat(response),
            list: flat(list.body.data),
          });
        }
        return snapshots;
      };
      const expected = await run(origin);
      const actual = await run(address);
      for (const [i, item] of expected.entries())
        assert.deepEqual(actual[i], item);
      assert.deepEqual(await crons(), before);
      assert.deepEqual(await rules(), timers);
      return actual;
    };
    await t.test(
      'Create and update preserve filters, explicit null sorts, omitted fields and system view type',
      async () => {
        const out = await replay(
          [
            ['POST', 'views', payload],
            ['POST', 'views', { name: 'only name' }],
            ['PUT', 'views', { id: '1', name: 'changed', sorts: null }],
            [
              'PUT',
              'views',
              {
                id: 2,
                name: 'personal',
                filters: [],
                filterRelation: 'and',
                sorts: [{ type: 'DESC', value: 'status' }],
              },
            ],
            ['POST', 'views', { name: 'personal' }, 409],
            ['PUT', 'views', { name: 'personal', id: 2 }],
            ['PUT', 'views', { name: 'personal', id: 3 }, 409],
            ['PUT', 'views', { name: 'missing', id: 999 }, 500],
          ],
          async () => {
            await sql(
              "INSERT INTO CrontabViews(id,name,type,isDisabled,position,createdAt,updatedAt) VALUES (1,'system',1,0,4500000000000000,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
            );
          },
        );
        assert.equal(out[2].list[0].type, 1);
        assert.equal(out[2].list[0].sorts, null);
        assert.equal(out[3].list[1].filterRelation, 'and');
      },
    );
    await t.test(
      'Move up, down, to either boundary and in the middle matches Node after every operation',
      async () => {
        const steps = ['a', 'b', 'c', 'd'].map((name) => [
          'POST',
          'views',
          { name },
        ]);
        const out = await replay([
          ...steps,
          ['PUT', 'views/move', { id: 4, fromIndex: 3, toIndex: 1 }],
          ['PUT', 'views/move', { id: 4, fromIndex: 1, toIndex: 2 }],
          ['PUT', 'views/move', { id: '3', fromIndex: '3', toIndex: 0 }],
          ['PUT', 'views/move', { id: 3, fromIndex: 0, toIndex: 3 }],
          ['PUT', 'views/move', { id: 15, fromIndex: 0, toIndex: 2 }, 500],
        ]);
        assert.deepEqual(
          out[7].list.map((x) => x.id),
          [1, 2, 4, 3],
        );
      },
    );
    await t.test(
      'View switches and batch delete do not touch cron rows with the same IDs',
      async () => {
        const out = await replay([
          ['POST', 'views', payload],
          ['POST', 'views', { name: 'B' }],
          ['PUT', 'views/disable', [1, '2', 2, 404]],
          ['PUT', 'views/enable', [2, 404]],
          ['DELETE', 'views', [2, 404, 2]],
        ]);
        assert.deepEqual(
          out[3].list.map((x) => x.isDisabled),
          [1, 0],
        );
        assert.equal(out[4].list.length, 1);
      },
    );
    await t.test(
      'Rebalancing preserves the pre-rebalance reply and the final persisted order',
      async () => {
        const out = await replay(
          [
            ['POST', 'views', { name: 'new' }],
            ['PUT', 'views/move', { id: 2, fromIndex: 1, toIndex: 0 }],
            ['PUT', 'views/move', { id: 1, fromIndex: 1, toIndex: 0 }],
          ],
          async () => {
            await sql(
              "INSERT INTO CrontabViews(id,name,type,isDisabled,position,createdAt,updatedAt) VALUES (1,'tiny',2,0,150,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
            );
          },
        );
        assert.equal(out[0].response.body.data.position, 75);
        assert.equal(out[0].list[1].position, 4499980000000000);
        assert.equal(out[2].list[0].position, 4499990000000000);
      },
    );
    await t.test(
      'Malformed writes are rejected by both routers without changing view state',
      async () => {
        const before = await rust('GET', 'views');
        for (const [method, path, value] of [
          ['POST', 'views', {}],
          ['POST', 'views', { name: '' }],
          ['POST', 'views', { ...payload, filters: null }],
          ['POST', 'views', { ...payload, sorts: 'no' }],
          ['PUT', 'views', { ...payload, id: 1, type: 1 }],
          ['PUT', 'views', { ...payload, id: 1, position: 1 }],
          ['PUT', 'views', { name: 'x' }],
          ['PUT', 'views/move', { id: 1, fromIndex: 1 }],
          ['PUT', 'views/disable', []],
          ['PUT', 'views/enable', ['bad']],
          ['DELETE', 'views', {}],
        ]) {
          const expected = await call(origin, method, path, value);
          assert.equal(expected.status, 400);
          const actual = await call(address, method, path, value);
          assert.equal(actual.status, expected.status);
          assert.deepEqual(
            actual.body.validation.body.keys,
            expected.body.validation.body.keys,
          );
        }
        assert.deepEqual(await rust('GET', 'views'), before);
      },
    );
    await t.test(
      'A rejected renumber rolls back both the new view and partially updated positions',
      async () => {
        await resetViews();
        await rust('POST', 'views', { name: 'tiny' });
        await sql('UPDATE CrontabViews SET position=150');
        const before = await rust('GET', 'views');
        await sql(
          "CREATE TRIGGER reject_position BEFORE UPDATE OF position ON CrontabViews WHEN NEW.id=2 BEGIN SELECT RAISE(ABORT,'fixture renumber'); END",
        );
        try {
          await rust('POST', 'views', { name: 'no' }, token, 503);
        } finally {
          await sql('DROP TRIGGER reject_position');
        }
        assert.deepEqual(await rust('GET', 'views'), before);
      },
    );
    await t.test(
      'Concurrent creates serialize the position calculation and enforce unique names',
      async () => {
        await resetViews();
        const results = await Promise.all(
          ['one', 'two', 'three', 'one'].map((name) =>
            call(address, 'POST', 'views', { name }),
          ),
        );
        assert.deepEqual(
          results.map((r) => r.status).sort(),
          [200, 200, 200, 409],
        );
        const { data } = await rust('GET', 'views');
        assert.deepEqual(
          data.map((r) => r.position),
          [2250000000000000, 1125000000000000, 562500000000000],
        );
      },
    );
    await t.test(
      'Restart restores imported timers and views, partial scope cannot import jobs',
      async () => {
        const before = await rust('GET', 'views');
        const previous = await crons();
        await stop('SIGKILL');
        await start('all');
        assert.deepEqual(await rust('GET', 'views'), before);
        assert.deepEqual(await enabledRules(), expectedRules);
        await stop();
        await start('1');
        await source('0 0 7 1 * task denied.js\n');
        await rust('GET', 'import', undefined, token, 409);
        await rust('PUT', 'views/disable', [2]);
        assert.equal(
          (await rust('GET', 'views')).data.find((r) => r.id === 2).isDisabled,
          1,
        );
        assert.deepEqual(await crons(), previous);
        await stop();
      },
    );
    await t.test(
      'An imported task fires through the native timer and settles through the supervisor',
      async () => {
        await start('all');
        await source('0 2 3 1 * * probe.js\n@minutely task probe.js\n');
        await rust('GET', 'import');
        const tasks = await crons();
        // develop consumes five fields. The sixth '*' belongs to the command.
        assert.equal(
          tasks.find((r) => r.command === '* probe.js').schedule,
          '0 2 3 1 *',
        );
        const fast = tasks.find((r) => r.command === 'task probe.js');
        const timeout = Date.now() + 72000;
        while (
          Date.now() < timeout &&
          !(await fs.stat(local('fired')).catch(() => null))
        )
          await sleep(200);
        assert.equal(
          (await fs.readFile(local('fired'), 'utf8')).trim(),
          String(fast.id),
        );
        await until(async () => {
          const [run] = await sql(
            'SELECT state,counted FROM CronTriggers WHERE cron_id=$1',
            [fast.id],
          );
          return run?.state === 'finished' && run.counted === 1;
        }, 'imported task settlement');
        await stop();
      },
    );
  },
);
