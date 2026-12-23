const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const os = require('node:os');
const path = require('node:path');
const { once } = require('node:events');
const { spawn, spawnSync } = require('node:child_process');
const { setTimeout: sleep } = require('node:timers/promises');
const { createRequire } = require('node:module');
const readline = require('node:readline');
const root =
  process.env.QL_PANEL_BASELINE_ROOT || path.resolve(__dirname, '../../..');
const base = createRequire(path.join(root, 'package.json'));
const binary =
  process.env.QL_SHADOW_BIN ||
  path.join(__dirname, '../../target/release/qinglong-server');
async function until(check, label, timeout = 10000) {
  const end = Date.now() + timeout;
  do {
    const found = await check();
    if (found) return found;
    await sleep(30);
  } while (Date.now() < end);
  throw new Error('Timed out waiting for ' + label);
}

test('Calendar and slot compatibility with develop', async (t) => {
  const fixture = base('./test/fixtures/cron-calendar-boundaries.json');
  const legacy = base('./test/fixtures/legacy-cron.json');
  // node-cron caches its timezone formatter. Use a fresh baseline per zone.
  for (const zone of ['UTC', 'Asia/Shanghai', 'America/New_York']) {
    await t.test('Local next runs in ' + zone, () => {
      const env = { ...process.env, TZ: zone };
      delete env.NODE_TEST_CONTEXT;
      const checks = [];
      function add(schedule, currentDate, count = 4) {
        const after = Date.parse(currentDate);
        checks.push({ schedule, after, count });
      }
      if (zone !== 'America/New_York') {
        for (const item of fixture.cases)
          add(item.schedule, item.currentDate, item.next[zone].length);
        for (const item of legacy.times)
          add(item.schedule, item.currentDate, item.next.length);
      }
      if (zone === 'UTC') {
        for (const item of legacy.validation)
          add(item.schedule, '2026-01-01T00:00:00Z', 2);
        for (const schedule of [
          '@minutely',
          '@annually',
          '@midnight',
          '@hourly',
          '@monthly',
          '0-30/7 * * * * *',
          '0 30 4 1 * FRI',
          '0 15 * * 2#3',
          '0 10 * * 0,1,6',
        ])
          add(schedule, '2026-02-01T11:59:59.500Z');
      }
      if (zone === 'America/New_York') {
        for (const currentDate of [
          '2026-03-08T04:59:59Z',
          '2026-11-01T03:59:59Z',
          '2026-11-01T05:30:00Z',
          '2026-11-01T06:00:00Z',
        ]) {
          for (const schedule of [
            '0 30 2 * * *',
            '0 30 1 * * *',
            '0 0 * * * *',
            '0 */15 * * * *',
          ])
            add(schedule, currentDate, 5);
        }
      }
      const baseline = spawnSync(
        process.execPath,
        [
          '-r',
          'ts-node/register/transpile-only',
          '-e',
          `
 const base=require('node:module').createRequire(process.argv[1]);
 const {upcomingSlots}=base('./back/cron/scheduling/cronScheduler');
 const {isValidCronSchedule}=base('./back/cron/scheduling/cronSchedule');
 const data=JSON.parse(require('node:fs').readFileSync(0,'utf8'));
 process.stdout.write(JSON.stringify(data.map(({schedule,after,count})=>isValidCronSchedule(schedule)?upcomingSlots(schedule,after,count):[])));
 `,
          path.join(root, 'package.json'),
        ],
        {
          env,
          encoding: 'utf8',
          timeout: 45000,
          input: JSON.stringify(checks),
        },
      );
      assert.equal(baseline.status, 0, baseline.stderr);
      JSON.parse(baseline.stdout).forEach((v, i) => {
        checks[i].expected = v;
      });
      const result = spawnSync(binary, ['--cron-slots'], {
        env,
        encoding: 'utf8',
        timeout: 25000,
        input:
          checks
            .map(({ schedule, after, count }) =>
              JSON.stringify({ schedule, after, count }),
            )
            .join('\n') + '\n',
      });
      assert.equal(result.status, 0, result.stderr);
      const values = result.stdout
        .trim()
        .split('\n')
        .map((x) => JSON.parse(x));
      assert.equal(values.length, checks.length);
      const diffs = [];
      for (const [i, item] of checks.entries())
        if (JSON.stringify(item.expected) !== JSON.stringify(values[i]))
          diffs.push([
            item.schedule,
            item.after,
            item.expected.slice(0, 5),
            values[i].slice(0, 5),
          ]);
      t.diagnostic(
        zone +
          ' ' +
          checks.length +
          ' schedules, ' +
          diffs.length +
          ' differences',
      );
      assert.equal(diffs.length, 0, JSON.stringify(diffs.slice(0, 14)));
    });
  }
});

test(
  'Rust native timers against the shared develop execution ledger',
  { timeout: 120000 },
  async (t) => {
    const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-timers-'));
    const db = path.join(dir, 'db/database.sqlite');
    const spool = path.join(dir, 'db/cron-exits');
    const events = path.join(dir, 'events');
    for (const folder of ['config', 'bin', 'db/cron-exits', 'log', '.tmp'])
      await fs.mkdir(path.join(dir, folder), { recursive: true });
    await fs.writeFile(path.join(dir, '.env'), '');
    for (const folder of ['shell', 'back'])
      await fs.symlink(path.join(root, folder), path.join(dir, folder), 'dir');
    Object.assign(process.env, {
      QL_DIR: dir,
      QL_DATA_DIR: dir,
      QL_SCHEDULER: 'node',
      NODE_ENV: 'production',
      PATH: path.join(dir, 'bin') + ':' + process.env.PATH,
    });
    // A real supervisor and shell run every fixture. The short task stands in
    // for a user's command, allowing the test to hold and release it precisely.
    await fs.writeFile(
      path.join(dir, 'bin/task'),
      '#!/bin/sh\nprintf "%s %s\\n" "$ID" "$QL_TRIGGER_ID" >> "$QL_DIR/events"\nwhile test -f "$QL_DIR/block-$ID";do sleep 0.03;done\nexit "$1"\n',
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
    const { slotId } = base('./back/cron/identity');
    const { systemOwner } = base('./back/cron/execution/cronProcess');
    const { GlobalCronBudget } = base('./back/cron/execution/globalCronBudget');
    const { writeExit, receiptPath } = base(
      './back/cron/settlement/exitReceipt.cjs',
    );
    const budget = new GlobalCronBudget(sequelize);
    const sql = async (text, bind = []) =>
      (await sequelize.query(text, { bind }))[0];
    const lines = async () =>
      (await fs.readFile(events, 'utf8').catch(() => ''))
        .trim()
        .split('\n')
        .filter(Boolean);
    const block = async (id) => fs.writeFile(path.join(dir, 'block-' + id), '');
    const release = async (id) =>
      fs.rm(path.join(dir, 'block-' + id), { force: true });
    const children = new Set();
    async function stop(child, signal = 'SIGTERM') {
      if (child.exitCode === null && !child.signalCode) {
        const done = once(child, 'exit');
        child.kill(signal);
        const [code] = await done;
        if (signal === 'SIGTERM') assert.equal(code, 0);
      }
      children.delete(child);
    }
    t.after(async () => {
      for (const file of await fs.readdir(dir))
        if (file.startsWith('block-')) await fs.unlink(path.join(dir, file));
      for (const child of children) await stop(child, 'SIGKILL');
      await sequelize.close();
      await fs.rm(dir, { recursive: true, force: true });
    });
    await sequelize.sync();
    await base('./back/data/schemaMigrations').migrateSchema(sequelize);
    const system = await SystemModel.create({
      type: 'systemConfig',
      info: { cronConcurrency: 1 },
    });
    const limit = (n) => system.update({ info: { cronConcurrency: n } });
    const schedule = '0 0 1 1 *';
    const task = (id, props = {}) =>
      CrontabModel.create({
        id,
        name: 'probe-' + id,
        schedule,
        command: '0',
        status: 1,
        isDisabled: 0,
        allow_multiple_instances: 0,
        recovery_from: Date.now() - 600000,
        ...props,
      });
    const resume = async (id, age = 3000, rule = schedule, index = 0) => {
      const at = Date.now() - age;
      const key = slotId(String(id), index, rule, at);
      await sql(
        "INSERT INTO CronTriggers(id,cron_id,source,owner,state,reason,resume_pending,scheduled_at,observed_at,queued_at,finished_at) VALUES($1,$2,'node','scheduler','skipped','restart',1,$3,$3,$3,$3)",
        [key, id, at],
      );
      return key;
    };
    const get = async (id) =>
      (await sql('SELECT * FROM CronTriggers WHERE id=$1', [id]))[0];
    const counted = (id) =>
      until(async () => {
        const row = await get(id);
        return row?.counted === 1 && row;
      }, 'settlement ' + id);
    const waiters = () => sql('SELECT * FROM CronConcurrencyWaiters');
    const leases = () => sql('SELECT * FROM CronConcurrencyLeases');
    const start = async (...ids) => {
      const child = spawn(binary, ['--native-scheduler', db, ids.join(',')], {
        stdio: ['ignore', 'pipe', 'inherit'],
      });
      children.add(child);
      const output = readline.createInterface({ input: child.stdout });
      const [line] = await Promise.race([
        once(output, 'line'),
        once(child, 'exit').then(() => {
          throw new Error('timer stopped before ready');
        }),
      ]);
      child.output = output;
      child.info = JSON.parse(line);
      assert.equal(child.info.ready, true);
      return child;
    };
    const reload = async (child) => {
      const line = once(child.output, 'line');
      child.kill('SIGHUP');
      const [value] = await line;
      return JSON.parse(value);
    };
    const reset = async () => {
      for (const child of children) await stop(child);
      await limit(1);
      for (const name of [
        'CronConcurrencyWaiters',
        'CronConcurrencyLeases',
        'CronStopRequests',
        'CronLegacyExitBookings',
        'CronBoundExitConflicts',
        'CronTriggers',
        'RunningInstances',
        'CrontabStats',
        'Crontabs',
      ])
        await sql('DELETE FROM ' + name);
      await fs.rm(events, { force: true });
      await fs.rm(spool, { force: true, recursive: true });
      await fs.mkdir(spool);
    };
    const holdNode = async () => {
      const now = Date.now();
      await sql(
        "INSERT INTO CronTriggers(id,cron_id,source,state,owner,queued_at,observed_at) VALUES('manual-owner',999,'manual','queued','http',$1,$1)",
        [now],
      );
      const token = await budget.acquire('manual-owner');
      return () => budget.release('manual-owner', token);
    };

    await t.test(
      'Node holds the only permit, Rust publishes its entire burst and keeps short and aged work ahead',
      async () => {
        await reset();
        const unlock = await holdNode();
        const keys = [];
        for (const [id, seconds, age] of [
          [101, 20, 5000],
          [102, 1, 4000],
          [103, 60, 35000],
        ]) {
          await task(id, {
            last_execution_time: 1,
            last_running_time: seconds,
          });
          keys.push(await resume(id, age));
        }
        const child = await start(101, 102, 103);
        await until(
          async () =>
            (await waiters()).length === 3 &&
            (
              await get(keys[0])
            ).queue_live_context,
          'occupancy sample',
        );
        assert.equal(
          JSON.parse((await get(keys[0])).queue_live_context).queue,
          'global',
        );
        assert.deepEqual(await lines(), []);
        assert.equal((await leases()).length, 1);
        await unlock();
        for (const id of keys) await counted(id);
        assert.deepEqual(
          await lines(),
          [103, 102, 101].map((n) => n + ' ' + keys[n - 101]),
        );
        assert.equal((await leases()).length, 0);
        assert.equal((await waiters()).length, 0);
        assert.equal(
          (await sql('SELECT sum(run_count) AS n FROM CrontabStats'))[0].n,
          3,
        );
        await stop(child);
      },
    );
    await t.test(
      'Native holder blocks real Node admission, live limit changes allow a second worker',
      async () => {
        await reset();
        await task(110);
        await block(110);
        const key = await resume(110);
        const child = await start(110);
        await until(async () => (await lines()).length, 'first task');
        const lease = (await leases())[0];
        assert.equal(
          lease.command_identity,
          systemOwner(Number(lease.command_identity.split(':')[1])),
        );
        const waiting = holdNode();
        await until(
          async () => (await waiters()).length === 1,
          'manual waiter',
        );
        assert.equal((await leases()).length, 1);
        await limit(2);
        const unlock = await waiting;
        assert.equal((await leases()).length, 2);
        await unlock();
        await release(110);
        await counted(key);
        await stop(child);
        assert.deepEqual(await leases(), []);
      },
    );
    await t.test(
      'Changed, timed out and cancelled waiters never receive launch authorization',
      async () => {
        await reset();
        const unlock = await holdNode();
        for (const id of [120, 121, 122])
          await task(id, id === 120 ? { max_queue_wait: 1 } : {});
        const timed = await resume(120),
          changed = await resume(121),
          cancelled = await resume(122);
        const child = await start(120, 121, 122);
        await until(
          async () => (await get(timed)).reason === 'queue_timeout',
          'deadline',
        );
        await sql('UPDATE Crontabs SET isDisabled=1 WHERE id=121');
        await sql(
          "UPDATE CronTriggers SET state='stopped',stop_requested=1,reason='cancelled' WHERE id=$1",
          [cancelled],
        );
        await until(async () => (await waiters()).length === 0, 'withdrawal');
        assert.equal((await get(changed)).reason, 'changed');
        assert.equal((await get(cancelled)).state, 'stopped');
        await unlock();
        await stop(child);
        assert.deepEqual(await lines(), []);
      },
    );
    await t.test(
      'A killed worker hands off the original wait and duplicate owners cannot run a slot twice',
      async () => {
        await reset();
        const unlock = await holdNode();
        await task(130, { command: '17' });
        const key = await resume(130);
        const child = await start(130);
        await until(async () => (await waiters()).length === 1, 'registered');
        const old = (await waiters())[0];
        const duplicate = spawnSync(binary, ['--native-scheduler', db, '130'], {
          timeout: 2500,
          encoding: 'utf8',
        });
        assert.notEqual(duplicate.status, 0);
        assert.match(duplicate.stderr, /already owns/);
        await stop(child, 'SIGKILL');
        const second = await start(130);
        assert.notEqual((await waiters())[0].token, old.token);
        await unlock();
        const run = await counted(key);
        assert.equal(run.exit_code, 17);
        assert.equal(run.state, 'failed');
        assert.ok(run.command_started_at >= run.started_at);
        await stop(second);
        await stop(await start(130));
        assert.deepEqual(await lines(), ['130 ' + key]);
        assert.equal(
          (await sql('SELECT fail_count FROM CrontabStats'))[0].fail_count,
          1,
        );
      },
    );
    await t.test(
      'Old supervisors and stop descendants occupy permits, stale process births are reclaimed',
      async () => {
        await reset();
        const live = systemOwner(process.pid),
          dead = live.replace(/^(crond:\d+:)\d+:/, '$10:');
        await sql(
          "INSERT INTO CronTriggers(id,cron_id,state,source,owner,command_identity,instance_id,observed_at) VALUES('foreign',901,'running','system','http',$1,801,$2)",
          [live, Date.now()],
        );
        await task(140);
        const id = await resume(140);
        const child = await start(140);
        await until(
          async () => (await get(id)).queue_live_context,
          'inherited supervisor',
        );
        await sql(
          'INSERT INTO CronStopRequests(instance_id,cron_id,pid,targets,signalled) VALUES(801,901,1,$1,1)',
          [JSON.stringify([live])],
        );
        await sql(
          "UPDATE CronTriggers SET command_identity=$1 WHERE id='foreign'",
          [dead],
        );
        await sleep(300);
        assert.deepEqual(await lines(), []);
        await sql(
          "INSERT INTO CronConcurrencyLeases(trigger_id,token,owner,command_identity) VALUES('foreign','stale',$1,$1)",
          [dead],
        );
        await sql('DELETE FROM CronStopRequests');
        await counted(id);
        assert.deepEqual(await leases(), []);
        await stop(child);
      },
    );
    await t.test(
      'Live seconds, additional schedules, reload and isolation from the Node receipt directory',
      async () => {
        await reset();
        const rule = '* * * * * *';
        await task(150, { extra_schedules: [{ schedule: rule }] });
        await task(151, { schedule: rule });
        await task(152, { schedule: rule, isDisabled: 1 });
        await task(153, { schedule: '@boot' });
        await task(154, { schedule: '@once' });
        writeExit('unrelated', 0, null, Date.now());
        const child = await start(150, 152, 153, 154);
        assert.equal(child.info.rules, 2);
        await until(async () => (await lines()).length >= 2, 'two live slots');
        await sql('UPDATE Crontabs SET isDisabled=1 WHERE id=150');
        assert.equal((await reload(child)).rules, 0);
        await until(
          async () => (await leases()).length === 0,
          'release last permit',
        );
        const records = await sql(
          "SELECT * FROM CronTriggers WHERE state='finished' ORDER BY scheduled_at",
        );
        assert.ok(records.length >= 2);
        for (const row of records) {
          assert.equal(row.id, slotId('150', 1, rule, row.scheduled_at));
          assert.equal(row.source, 'node');
          assert.equal(row.counted, 1);
        }
        const seen = await lines();
        await sleep(1150);
        assert.deepEqual(await lines(), seen);
        assert.equal(seen.length, records.length);
        await fs.access(receiptPath('unrelated'));
        await stop(child);
      },
    );
    await t.test(
      'Latest missed slot and skip-if-pending share one durable identity across restarts',
      async () => {
        await reset();
        const time = Date.now();
        const rule = '* * * * * *';
        await task(160, {
          schedule: rule,
          skip_if_pending: true,
          catchup_seconds: 30,
          recovery_from: time - 60000,
        });
        await block(160);
        const child = await start(160);
        await until(async () => (await lines()).length, 'catch-up');
        const [run] = await sql(
          "SELECT * FROM CronTriggers WHERE source='recovery'",
        );
        assert.ok(run.scheduled_at >= Math.floor(time / 1000) * 1000);
        assert.equal(run.id, slotId('160', 0, rule, run.scheduled_at));
        await until(
          async () =>
            (
              await sql("SELECT id FROM CronTriggers WHERE reason='pending'")
            ).length,
          'pending skip',
        );
        await sql('UPDATE Crontabs SET isDisabled=1 WHERE id=160');
        await reload(child);
        await release(160);
        await counted(run.id);
        await stop(child);
        assert.equal((await lines()).length, 1);
      },
    );

    await t.test(
      'With a waiting task an edited schedule invalidates the original slot even without a revision bump',
      async () => {
        await reset();
        const unlock = await holdNode();
        await task(170);
        const key = await resume(170);
        const child = await start(170);
        await until(async () => (await waiters()).length === 1, 'waiting');
        await sql("UPDATE Crontabs SET schedule='0 0 1 2 *' WHERE id=170");
        await reload(child);
        assert.equal((await get(key)).reason, 'changed');
        await unlock();
        await stop(child);
        assert.deepEqual(await lines(), []);
      },
    );
    await t.test(
      'Graceful stop preserves queued work, and rolled back bindings cannot release the pipe',
      async () => {
        await reset();
        const unlock = await holdNode();
        await task(180);
        const key = await resume(180);
        const child = await start(180);
        await stop(child);
        assert.equal((await get(key)).resume_pending, 1);
        assert.equal((await waiters()).length, 0);
        await unlock();
        await sql(
          "CREATE TRIGGER abort_binding BEFORE INSERT ON RunningInstances BEGIN SELECT RAISE(ABORT,'test rollback'); END",
        );
        const next = await start(180);
        try {
          await until(
            async () =>
              (
                await fs.readdir(spool)
              ).some((n) => n.startsWith('.unstarted.' + key + '.')),
            'authorization pipe to close',
          );
          assert.deepEqual(await lines(), []);
          assert.equal((await get(key)).state, 'queued');
          assert.deepEqual(await leases(), []);
        } finally {
          await sql('DROP TRIGGER abort_binding');
        }
        await counted(key);
        assert.deepEqual(await lines(), ['180 ' + key]);
        await stop(next);
      },
    );
    await t.test(
      'Killing the timer leaves an authorized child in the global budget until its real exit',
      async () => {
        await reset();
        await task(190);
        await task(191);
        await block(190);
        const first = await resume(190);
        const child = await start(190);
        await until(
          async () => (await lines()).length === 1,
          'authorized command',
        );
        const bound = (await get(first)).command_identity;
        await stop(child, 'SIGKILL');
        const second = await resume(191);
        const next = await start(190, 191);
        await until(
          async () => (await get(second)).queue_live_context,
          'inherited holder',
        );
        assert.equal((await leases())[0].command_identity, bound);
        assert.equal((await lines()).length, 1);
        await release(190);
        await counted(first);
        await counted(second);
        assert.deepEqual(await lines(), ['190 ' + first, '191 ' + second]);
        assert.equal(
          (await sql('SELECT sum(run_count) AS n FROM CrontabStats'))[0].n,
          2,
        );
        await stop(next);
      },
    );
    await t.test(
      'Single-instance overlap and the six-request cap survive a burst of accepted slots',
      async () => {
        await reset();
        await limit(2);
        await task(200);
        await block(200);
        const keys = [];
        for (let i = 0; i < 7; i++)
          keys.push(await resume(200, 12000 - i * 100));
        const child = await start(200);
        await until(async () => (await lines()).length === 1, 'first command');
        await until(
          async () =>
            (
              await sql("SELECT id FROM CronTriggers WHERE reason='overlap'")
            ).length === 5,
          'overlap skips',
        );
        assert.equal((await get(keys[6])).reason, 'capacity');
        await release(200);
        await counted(keys[0]);
        await stop(child);
        assert.equal((await lines()).length, 1);
      },
    );
  },
);
