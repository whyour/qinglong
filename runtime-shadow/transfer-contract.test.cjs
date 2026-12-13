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
  process.env.QL_PANEL_BASELINE_ROOT || path.resolve(__dirname, '..');
const base = createRequire(path.join(root, 'package.json'));
const binary =
  process.env.QL_SHADOW_BIN ||
  path.join(__dirname, 'target/release/qinglong-runtime-shadow');
async function until(check, label) {
  const end = Date.now() + 20000;
  while (Date.now() < end) {
    const item = await check();
    if (item) return item;
    await sleep(50);
  }
  throw new Error('timed out: ' + label);
}
test(
  'Durable scheduler recovery against develop and BusyBox',
  { timeout: 300000 },
  async (t) => {
    const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-transfer-'));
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
    let child, address, grpc, daemon;
    const stopDaemon = async () => {
      if (daemon && daemon.exitCode === null && !daemon.signalCode) {
        const exit = once(daemon, 'exit');
        daemon.kill('SIGKILL');
        await exit;
      }
      daemon = null;
    };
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
      await stopDaemon();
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
        signal: AbortSignal.timeout(52000),
      });
      return { status: response.status, body: await response.json() };
    };
    const health = () => request('/api/health', undefined, null, null, 'GET');
    const start = async (scope, options = {}) => {
      child = spawn(binary, ['--http', db, '0'], {
        env: {
          ...process.env,
          QL_RUST_SCHEDULER: 'native',
          QL_RUST_CRON_IDS: scope,
          QL_RUST_DURABLE: '1',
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
      if (options.noProbe) return;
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

    const { slotId } = base('./back/cron/identity');
    const events = async (id) =>
      (await lines())
        .filter((s) => s.startsWith(id + ' '))
        .map((s) => s.split(' ')[1]);
    const records = async (id) =>
      sql(
        'SELECT * FROM CronTriggers WHERE cron_id=$1 ORDER BY scheduled_at,observed_at',
        [id],
      );
    const done = async (id, count) =>
      until(async () => {
        const rows = await records(id);
        return (
          rows.length >= count &&
          rows.every((r) => r.state === 'finished' && r.counted === 1) &&
          rows
        );
      }, 'counted ' + id + ' x' + count);
    const exact = async (id, count) => {
      const rows = await done(id, count);
      assert.equal(rows.length, count);
      assert.deepEqual((await events(id)).sort(), rows.map((r) => r.id).sort());
      assert.equal(new Set(rows.map((r) => r.id)).size, count);
      return rows;
    };
    const created = async (schedule) =>
      api('POST', '', { command: 'task probe', schedule });
    const next = async (id) =>
      (
        await sql('SELECT next_at FROM RustCronCursors WHERE cron_id=$1', [id])
      )[0].next_at;
    const scenario = async (label, body) => {
      let complete = false;
      await t.test(label, async () => {
        await body();
        complete = true;
      });
      if (!complete) throw new Error('Fixture stopped after ' + label);
    };
    const opts = { QL_RUST_BOOT_ID: 'boot-A', QL_RUST_ONCE_AT: '1' };
    await task(10, { schedule: '@boot' });
    await task(11, { schedule: '@boot' });
    await task(12, { schedule: '@boot', isDisabled: 1 });
    await task(13, { schedule: '@once' });
    await scenario(
      'One logical boot survives loss of a running owner and a queued waiter',
      async () => {
        await block(10);
        await block(11);
        await start('all', opts);
        await until(async () => (await lines()).length === 1, 'one boot start');
        const initial = await sql(
          "SELECT id,state FROM CronTriggers WHERE source='boot' ORDER BY state",
        );
        assert.deepEqual(
          initial.map((x) => x.state),
          ['queued', 'running'],
        );
        await stop('SIGKILL');
        await start('all', opts);
        await release(10);
        await release(11);
        for (const id of [10, 11])
          assert.equal((await exact(id, 1))[0].source, 'boot');
        assert.deepEqual(await events(12), []);
        assert.deepEqual(await events(13), []);
        const added = await created('@boot');
        await api('PUT', '/enable', [12]);
        child.kill('SIGHUP');
        await stop('SIGKILL');
        await start('all', opts);
        assert.deepEqual(await records(added.id), []);
        assert.deepEqual(await records(12), []);
        await stop();
        opts.QL_RUST_BOOT_ID = 'boot-B';
        await start('all', opts);
        for (const id of [10, 11, 12, added.id])
          await exact(id, id <= 11 ? 2 : 1);
        assert.deepEqual(await events(13), []);
        await api('PUT', '/run', [13]);
        await exact(13, 1);
      },
    );
    await scenario(
      'Bare once remains manual; timed once crosses downtime and survives edits, rollback and reload',
      async () => {
        const target = Date.now() + 1600;
        const first = await created('@once ' + target);
        const second = await created('@once ' + Math.ceil(target / 1000));
        await api('PUT', '/disable', [second.id]);
        await api(
          'POST',
          '',
          { command: 'task probe', schedule: '@once tomorrow' },
          409,
        );
        await stop('SIGKILL');
        await sleep(Math.max(0, target - Date.now() + 1100));
        await sql(
          'CREATE TRIGGER reject_once BEFORE INSERT ON CronTriggers WHEN NEW.cron_id=' +
            first.id +
            " BEGIN SELECT RAISE(ABORT,'injected once rollback'); END",
        );
        try {
          await start('all', { ...opts, noProbe: 'yes' });
          await until(
            async () => (await health()).status === 503,
            'failed submission makes scheduler unhealthy',
          );
          assert.deepEqual(
            await sql("SELECT * FROM RustCronSpecial WHERE kind='once'"),
            [],
          );
          assert.deepEqual(await records(first.id), []);
        } finally {
          await sql('DROP TRIGGER reject_once');
        }
        await until(
          async () => (await health()).status === 200,
          'healthy after rollback',
        );
        const [run] = await exact(first.id, 1);
        assert.equal(run.scheduled_at, target);
        assert.deepEqual(await records(second.id), []);
        await api('PUT', '/enable', [second.id]);
        await exact(second.id, 1);
        await api('PUT', '/disable', [first.id]);
        await api('PUT', '/enable', [first.id]);
        await stop('SIGKILL');
        await start('all', opts);
        child.kill('SIGHUP');
        await sleep(300);
        await exact(first.id, 1);
        await exact(second.id, 1);
        const later = await created('@once ' + (Date.now() + 800));
        await exact(later.id, 1);
      },
    );
    const rule = '* * * * * *';
    const verifyRange = async (id, from, to) => {
      const expected = [];
      for (let ms = from; ms < to; ms += 1000)
        expected.push(slotId(String(id), 0, rule, ms));
      const rows = await exact(id, expected.length);
      assert.deepEqual(
        rows.map((r) => r.id),
        expected,
      );
      console.log(
        'slot-range',
        JSON.stringify({ id, from, to, count: expected.length }),
      );
    };
    await scenario(
      'Downtime beyond queue capacity replays every second exactly once through a second kill',
      async () => {
        const live = await created(rule);
        await done(live.id, 1);
        await stop('SIGKILL');
        const first = (await records(live.id))[0].scheduled_at;
        const saved = await next(live.id);
        // Re-read an already committed slot, as when the old owner also
        // published during a lost acknowledgement. It must not run again.
        await sql('UPDATE RustCronCursors SET next_at=$1 WHERE cron_id=$2', [
          first,
          live.id,
        ]);
        await sleep(8200);
        await block(live.id);
        await start('all', opts);
        await until(
          async () =>
            (await next(live.id)) > saved &&
            (await events(live.id)).length === 2,
          'cursor moved',
        );
        await stop('SIGKILL');
        await start('all', opts);
        // More than six new slots arrive while the inherited job is running.
        // They must not overflow the live queue when recovery catches up.
        await sleep(7300);
        await release(live.id);
        await until(
          async () =>
            (await next(live.id)) > Date.now() + 350 &&
            (await records(live.id)).every((r) => r.counted === 1),
          'backlog drained',
        );
        await stop();
        const end = await next(live.id);
        assert.ok(end - saved >= 15000);
        await verifyRange(live.id, first, end);
        await sql('UPDATE Crontabs SET isDisabled=1 WHERE id=$1', [live.id]);
      },
    );
    await scenario(
      'A matching never-started witness restores a scheduled slot; an ambiguous death does not',
      async () => {
        const { createHash } = require('node:crypto');
        const boot = (
          await fs.readFile('/proc/sys/kernel/random/boot_id', 'utf8')
        ).trim();
        const pid = 2147483000;
        const owner = 'crond:' + pid + ':100:' + boot;
        for (const id of [50, 51]) {
          const time = Math.floor(Date.now() / 1000) * 1000;
          const key = slotId(String(id), 0, '0 0 1 1 *', time);
          await task(id);
          await sql(
            "INSERT INTO CronTriggers (id,cron_id,source,state,owner,queued_at,observed_at,scheduled_at,started_at,command_identity,process_identity,counted) VALUES ($1,$2,'node','running','rust-timer',$3,$3,$3,$3,$4,$4,0)",
            [key, id, time, owner],
          );
          if (id === 50)
            await fs.writeFile(
              path.join(
                dir,
                'db/cron-exits',
                '.unstarted.' +
                  key +
                  '.' +
                  createHash('sha256').update(owner).digest('hex'),
              ),
              '',
            );
        }
        await start('all', opts);
        await exact(50, 1);
        assert.deepEqual(await events(51), []);
        assert.equal((await records(51))[0].state, 'unknown');
        await stop();
      },
    );
    const spool = path.join(dir, 'spool');
    const rootFile = path.join(spool, 'root');
    await fs.mkdir(spool, { mode: 0o700 });
    const system = { ...opts, QL_RUST_CROND_DIR: spool };
    const rejected = async (env, expected) => {
      const proc = spawn(binary, ['--http', db, '0'], {
        env: {
          ...process.env,
          QL_RUST_SCHEDULER: 'native',
          QL_RUST_CRON_IDS: 'all',
          QL_RUST_DURABLE: '1',
          ...env,
        },
        stdio: ['ignore', 'ignore', 'pipe'],
        timeout: 10000,
      });
      let diagnostic = '';
      proc.stderr.on('data', (data) => (diagnostic += data));
      const [code] = await once(proc, 'close');
      assert.ok(code !== null && code !== 0);
      assert.match(diagnostic, expected);
    };
    await scenario(
      'Reject an unmanaged spool; expose only portable, enabled numeric plans and no script text',
      async () => {
        await fs.writeFile(rootFile, '* * * * * unrelated\n');
        await rejected(system, /unmanaged crontab/);
        assert.equal(
          await fs.readFile(rootFile, 'utf8'),
          '* * * * * unrelated\n',
        );
        await fs.unlink(rootFile);
        await task(60, { schedule: '0 0 * * 7' });
        await task(61, { schedule: '0 0 1 * 1' });
        await task(62, { schedule: '* * * * *', isDisabled: 1 });
        await start('all', system);
        const body = await fs.readFile(rootFile, 'utf8');
        assert.doesNotMatch(body, /pulse-6[012]|task |control-/);
        await api('PUT', '/enable', [62]);
        await until(
          async () =>
            (await fs.readFile(rootFile, 'utf8')).includes('.pulse-62'),
          'spool installation',
        );
        await api('PUT', '/disable', [62]);
        await until(
          async () =>
            !(await fs.readFile(rootFile, 'utf8')).includes('.pulse-62'),
          'spool removal',
        );
      },
    );
    await scenario(
      'BusyBox crond dispatch, duplicate pulse and missed minute fallback share the same slot',
      async () => {
        const busy = process.env.QL_TEST_BUSYBOX;
        assert.ok(
          busy,
          'point QL_TEST_BUSYBOX at the isolated musl loader and BusyBox',
        );
        if (Date.now() % 60000 > 54000)
          await sleep(61000 - (Date.now() % 60000));
        const id = 62;
        await api('PUT', '/enable', [id]);
        const first = await next(id);
        await until(
          async () =>
            (await fs.readFile(rootFile, 'utf8')).includes('.pulse-62'),
          'published',
        );
        daemon = spawn(
          path.join(busy, 'ld'),
          [path.join(busy, 'busybox'), 'crond', '-f', '-d', '5', '-c', spool],
          { stdio: ['ignore', 'ignore', 'inherit'] },
        );
        await sleep(Math.max(0, first - Date.now() + 1000));
        assert.equal(daemon.exitCode, null);
        const [tick] = await exact(id, 1);
        assert.equal(tick.source, 'system');
        assert.equal(tick.id, slotId(String(id), 0, '* * * * *', first));
        await stopDaemon();
        await fs.writeFile(path.join(spool, '.pulse-62'), '');
        await stop('SIGKILL');
        await start('all', system);
        await exact(id, 1);
        const missing = first + 60000;
        await sleep(Math.max(0, missing - Date.now() + 2900));
        const [, fallback] = await exact(id, 2);
        assert.equal(fallback.source, 'recovery');
        assert.equal(fallback.id, slotId(String(id), 0, '* * * * *', missing));
        await api('PUT', '/disable', [id]);
        await stop();
      },
    );

    // Let develop commit the replacement normally. Drop only the reply and
    // kill the client in the narrow window before it can publish the next phase.
    const registered = base('./back/schedule/registeredPlans');
    const actual = registered.registeredAdd;
    let loseReply = false;
    registered.registeredAdd = (call, reply) =>
      actual(call, (error, response) => {
        if (!error && loseReply && call.request.replace) {
          loseReply = false;
          child.kill('SIGKILL');
          return;
        }
        reply(error, response);
      });
    const { GrpcServerService } = base('./back/services/grpc');
    grpc = new GrpcServerService();
    const port = await grpc.initialize();
    base('./back/config').default.grpcPort = port;
    const handoff = { GRPC_PORT: String(port), QL_RUST_CRON_HANDOFF: 'node' };
    const CronService = base('./back/services/cron').default;
    const service = new CronService(console);

    const baseline = await service.create({
      name: 'annual',
      command: 'task probe',
      schedule: '0 0 1 1 *',
    });
    const lock = path.join(dir, 'config', 'crontab.list.scheduler.lock');
    const journal = async () =>
      (await sql('SELECT * FROM RustCronTransfer'))[0];
    await scenario(
      'Withdrawal ACK lost after real mTLS replace; fence mode and replay across the actual stale lease',
      async () => {
        assert.ok(scheduleStacks.has(String(baseline.id)));
        await task(90, { schedule: rule });
        loseReply = true;
        await start('all', { ...handoff, noProbe: 'yes' });
        await until(
          () => child.signalCode === 'SIGKILL',
          'lost withdrawal ack',
        );
        assert.equal(scheduleStacks.size, 0);
        const { phase, since } = await journal();
        assert.equal(phase, 'withdrawing');
        await rejected({}, /unfinished durable Node handoff/);
        await start('all', handoff);
        assert.equal((await journal()).phase, 'active');
        assert.equal(scheduleStacks.size, 0);
        const from = Math.floor(since / 1000) * 1000 + 1000;
        assert.ok(Date.now() - since > 26000);
        await until(
          async () =>
            (await next(90)) > Date.now() + 350 &&
            (await records(90)).every((r) => r.counted === 1),
          'handoff replay',
        );
        const end = await next(90);
        await api('PUT', '/disable', [90]);
        await verifyRange(90, from, end);
      },
    );
    await scenario(
      'A lost handback reply cannot leave two owners or a stale journal',
      async () => {
        loseReply = true;
        child.kill('SIGTERM');
        await until(() => child.signalCode === 'SIGKILL', 'lost handback ack');
        assert.equal((await journal()).phase, 'returning');
        assert.ok(scheduleStacks.has(String(baseline.id)));
        // The first test waited the full stale period. Age only this private fixture.
        await fs.utimes(lock, new Date(0), new Date(0));
        await start('all', handoff);
        assert.equal(scheduleStacks.size, 0);
        await stop();
        assert.equal(await journal(), undefined);
        await assert.rejects(fs.stat(lock), { code: 'ENOENT' });
        assert.equal(scheduleStacks.get(String(baseline.id)).length, 1);
        assert.deepEqual(await sql('SELECT * FROM CronConcurrencyWaiters'), []);
        assert.deepEqual(await sql('SELECT * FROM CronConcurrencyLeases'), []);
      },
    );
  },
);
