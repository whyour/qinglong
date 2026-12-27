const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const os = require('node:os');
const fs = require('node:fs/promises');
const { randomBytes } = require('node:crypto');
const { spawn, execFile } = require('node:child_process');
const { promisify } = require('node:util');
const { createRequire } = require('node:module');
const { once } = require('node:events');
const { setTimeout: sleep } = require('node:timers/promises');
const readline = require('node:readline');
const jwt = require('jsonwebtoken');
const run = promisify(execFile);
const root =
  process.env.QL_PANEL_BASELINE_ROOT || path.resolve(__dirname, '../../..');
const base = createRequire(path.join(root, 'package.json'));
const binary =
  process.env.QL_SHADOW_BIN ||
  path.join(__dirname, '../../target/release/qinglong-server');
async function until(fn, expected, timeout = 12000) {
  const deadline = Date.now() + timeout;
  do {
    const result = await fn();
    if (result) return result;
    await sleep(50);
  } while (Date.now() < deadline);
  throw Error('Timed out waiting for ' + expected);
}

test(
  'Rust scheduler recovery and execution ledger against develop',
  { timeout: 110000 },
  async (t) => {
    const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-recovery-'));
    const secret = randomBytes(32).toString('hex');
    Object.assign(process.env, {
      QL_DIR: dir,
      QL_DATA_DIR: dir,
      JWT_SECRET: secret,
      NODE_ENV: 'production',
      GRPC_PORT: '0',
      BIND_HOST_GRPC: '127.0.0.1',
      QL_SCHEDULER: 'node',
      QlBaseUrl: '/panel',
    });
    const dbDir = path.join(dir, 'db'),
      db = path.join(dbDir, 'database.sqlite'),
      exits = path.join(dbDir, 'cron-exits');
    for (const folder of [
      'config',
      'bin',
      'db/cron-exits',
      '.tmp',
      'log',
      'scripts',
    ])
      await fs.mkdir(path.join(dir, folder), { recursive: true });
    await fs.writeFile(path.join(dir, '.env'), '');
    base('reflect-metadata');
    base('typedi').Container.set('logger', console);
    const { sequelize } = base('./back/data');
    const { SystemModel } = base('./back/data/system');
    const { CrontabModel } = base('./back/data/cron');
    const { RunningInstanceModel } = base('./back/data/runningInstance');
    const { shareStore, keyvStore } = base('./back/shared/store');
    const { TriggerHistory } = base('./back/cron/history');
    const { writeExit, receiptPath } = base(
      './back/cron/settlement/exitReceipt.cjs',
    );
    const history = new TriggerHistory(sequelize);
    base('./back/data/subscription');
    base('./back/data/dependence');
    base('./back/data/notify');
    base('./back/data/cronStats');
    base('./back/data/cronView');
    base('./back/data/env');
    const sql = async (statement, bind = []) =>
      (await sequelize.query(statement, { bind }))[0];
    const children = new Set();
    let grpc;
    const { scheduleStacks } = base('./back/schedule/data');
    const cancelTimers = () => {
      for (const jobs of scheduleStacks.values())
        for (const job of jobs) job.cancel();
      scheduleStacks.clear();
    };
    const stop = async (child) => {
      if (child.exitCode === null && !child.signalCode) {
        const done = once(child, 'exit');
        child.kill('SIGKILL');
        await done;
      }
      children.delete(child);
    };
    t.after(async () => {
      for (const child of children) await stop(child);
      cancelTimers();
      grpc?.getServer().forceShutdown();
      await keyvStore.disconnect();
      await sequelize.close();
      await fs.rm(dir, { recursive: true, force: true });
    });
    await sequelize.sync();
    await base('./back/data/schemaMigrations').migrateSchema(sequelize);
    const system = await SystemModel.create({
      type: 'systemConfig',
      info: { cronConcurrency: 2 },
    });
    const token = jwt.sign(
      { exp: Math.floor(Date.now() / 1000) + 1200 },
      secret,
      { algorithm: 'HS384' },
    );
    await shareStore.updateAuthInfo({
      username: 'fixture',
      token,
      tokens: { desktop: [{ value: token }] },
    });
    const native = async () =>
      JSON.parse(
        (await run(binary, ['--recover-exits', db], { timeout: 10000 })).stdout,
      );
    const reference = () =>
      sequelize.transaction((tx) => history.replayPublishedExits(tx));
    const spawnPanel = async (port, restore = true) => {
      const child = spawn(binary, ['--http', db, '0'], {
        env: {
          ...process.env,
          GRPC_PORT: String(port),
          QL_RUST_SCHEDULER: restore ? 'restore' : 'off',
        },
        stdio: ['ignore', 'pipe', 'inherit'],
      });
      children.add(child);
      const lines = readline.createInterface({ input: child.stdout });
      const [addr] = await Promise.race([
        once(lines, 'line'),
        once(child, 'exit').then(() => {
          throw Error('panel exited before listening');
        }),
      ]);
      const call = (route, body) =>
        fetch(
          'http://' + addr + '/panel/api/' + route,
          body === undefined
            ? { signal: AbortSignal.timeout(4000) }
            : {
                method: 'POST',
                headers: {
                  'content-type': 'application/json',
                  authorization: 'Bearer ' + token,
                },
                body: JSON.stringify(body),
                signal: AbortSignal.timeout(6000),
              },
        );
      const health = async () => {
        const res = await call('health');
        const x = await res.json();
        assert.equal(x.code, res.status);
        assert.equal(x.data.services.http, true);
        assert.equal(x.data.services.grpc, x.code === 200);
        return res.status;
      };
      return { child, health, call };
    };
    const now = Date.now(),
      start = now - 864000000;
    const reset = async () => {
      for (const table of [
        'CronManualSubmissions',
        'CronConcurrencyLeases',
        'CronStopRequests',
        'CronBoundExitConflicts',
        'CronLegacyExitBookings',
        'CronExitObservations',
        'CronTriggers',
        'RunningInstances',
        'CrontabStats',
        'CronPrunedUnknownRuns',
        'CronUnmatchedBoundExits',
        'CronStatRetention',
        'CronHistoryRetention',
        'Crontabs',
      ])
        await sql('DELETE FROM ' + table);
      await fs.rm(path.join(dir, '.tmp', 'cron-start-run-a'), { force: true });
      for (const name of await fs.readdir(dbDir))
        if (name.startsWith('.pending.'))
          await fs.unlink(path.join(dbDir, name));
      await fs.rm(exits, { recursive: true, force: true });
      await fs.mkdir(exits);
    };
    const seed = async (id = 'run-a', stopped = false) => {
      await CrontabModel.create({
        id: 100,
        command: 'fixture',
        schedule: '0 0 * * *',
        isDisabled: 1,
        status: 0,
        log_path: 'log-a',
        last_instance_id: 301,
        last_execution_time: Math.floor(start / 1000),
      });
      await RunningInstanceModel.create({
        id: 301,
        cron_id: 100,
        started_at: Math.floor(start / 1000),
        status: 0,
        log_path: 'log-a',
      });
      await sql(
        "INSERT INTO CronTriggers(id,cron_id,source,state,owner,started_at,observed_at,instance_id,log_path,stop_requested) VALUES($1,100,'node','running','fixture-owner',$2,$2,301,'log-a',$3)",
        [id, start, Number(stopped)],
      );
    };
    const snapshot = async () => ({
      trigger: await sql(
        'SELECT id,state,reason,exit_code,started_at,finished_at,counted,exit_pending,script_started_at FROM CronTriggers ORDER BY id',
      ),
      instance: await sql(
        'SELECT id,status,exit_code,finished_at FROM RunningInstances ORDER BY id',
      ),
      task: await sql(
        'SELECT id,status,last_running_time,log_path,last_instance_id FROM Crontabs ORDER BY id',
      ),
      daily: await sql(
        'SELECT ref_id,date,run_count,success_count,fail_count,total_time,max_time,fixed_max_time FROM CrontabStats ORDER BY date,ref_id',
      ),
      booking: await sql(
        'SELECT trigger_id,cron_id,source,started_at,finished_at,outcome,stopped,day,bound FROM CronLegacyExitBookings ORDER BY trigger_id',
      ),
      conflicts: await sql(
        'SELECT * FROM CronBoundExitConflicts ORDER BY trigger_id,finished_at,outcome',
      ),
      proof: await sql(
        'SELECT * FROM CronUnmatchedBoundExits ORDER BY trigger_id',
      ),
    });
    const compare = async (setup, check) => {
      let a;
      for (const replay of [reference, native]) {
        await reset();
        await setup(replay);
        const result = await snapshot();
        if (replay === reference) a = result;
        else {
          assert.deepEqual(result, a);
          await check(result);
        }
      }
    };
    await t.test(
      'Settlement matches Node for exit codes, signals, cancellation, clock rollback and duplicate publications',
      async () => {
        for (const [code, signal, stopped, elapsed] of [
          [0, null, false, 2501],
          [19, null, false, 2302],
          [null, 'SIGTERM', false, 3070],
          [null, 'SIGTERM', true, 2244],
          [0, null, false, -1],
        ]) {
          await compare(
            async (replay) => {
              await seed('run-a', stopped);
              writeExit('run-a', code, signal, start + elapsed);
              writeExit('run-a', code, signal, start + elapsed);
              await replay();
              await replay();
            },
            async (result) => {
              assert.equal(result.daily[0].run_count, 1);
              assert.equal(result.daily[0].total_time, Math.max(0, elapsed));
              assert.deepEqual(await fs.readdir(exits), []);
            },
          );
        }
      },
    );
    await t.test(
      'Settlement reads partial metadata witnesses, samples and private recovery slots',
      async () => {
        for (const where of ['marker', 'claim', 'bin']) {
          await compare(
            async (replay) => {
              await seed();
              writeExit('run-a', 0, null, start + 2000);
              await fs.writeFile(
                path.join(dir, '.tmp', 'cron-start-run-a'),
                String(start + 10),
              );
              const source = receiptPath('run-a');
              const raw = await fs.readFile(source);
              const marker = (await fs.readdir(exits)).find((n) =>
                n.startsWith('.pending.'),
              );
              await fs.rm(exits, { recursive: true });
              await fs.mkdir(exits);
              if (where === 'marker')
                await fs.writeFile(
                  path.join(exits, marker),
                  raw.subarray(0, 12),
                );
              if (where === 'claim') {
                const folder = path.join(exits, '.claim-bound.run-a.abc123');
                await fs.mkdir(folder);
                await fs.writeFile(path.join(folder, '.pending.claimed'), raw);
              }
              if (where === 'bin')
                await fs.writeFile(
                  path.join(
                    dbDir,
                    '.pending.run-a.r-00000000-0000-4000-8000-000000000001',
                  ),
                  raw,
                );
              await replay();
            },
            async (r) => {
              assert.equal(r.trigger[0].script_started_at, start + 10);
              await assert.rejects(
                fs.stat(path.join(dir, '.tmp', 'cron-start-run-a')),
                { code: 'ENOENT' },
              );
              assert.equal(r.daily[0].run_count, 1);
            },
          );
        }
      },
    );
    await t.test(
      'Settlement retracts conflicting contributions and cannot count disputed evidence again',
      async () => {
        await compare(
          async (replay) => {
            await seed();
            writeExit('run-a', 0, null, start + 1000);
            await replay();
            writeExit('run-a', 3, null, start + 3000);
            await replay();
            await replay();
          },
          async (r) => {
            assert.equal(r.trigger[0].state, 'unknown');
            assert.equal(r.conflicts.length, 2);
            assert.equal(r.daily.length, 0);
          },
        );
      },
    );
    await t.test(
      'Settlement requires corroboration for legacy JSON and protects a newer task instance',
      async () => {
        await compare(
          async (replay) => {
            await seed();
            await sql(
              "INSERT INTO CronExitObservations(trigger_id,outcome,finished_at) VALUES('run-a','7',$1)",
              [start + 2100],
            );
            await fs.writeFile(
              receiptPath('run-a'),
              JSON.stringify({ code: 7, signal: null, time: start + 2100 }),
            );
            await RunningInstanceModel.create({
              id: 302,
              cron_id: 100,
              started_at: Math.floor(now / 1000),
              status: 0,
              log_path: 'replacement',
            });
            await sql(
              "UPDATE Crontabs SET last_instance_id=302,last_execution_time=$1,log_path='replacement' WHERE id=100",
              [Math.floor(now / 1000)],
            );
            await replay();
          },
          async (r) => {
            assert.equal(r.task[0].log_path, 'replacement');
            assert.equal(r.daily[0].fail_count, 1);
            assert.equal(r.booking[0].bound, 0);
          },
        );
      },
    );
    await t.test(
      'Settlement credits pruned unknown executions without reviving expired statistics',
      async () => {
        for (const retained of [true, false]) {
          await compare(
            async (replay) => {
              await seed();
              await sql('DELETE FROM CronTriggers');
              await sql('DELETE FROM RunningInstances');
              await sql(
                "INSERT INTO CronPrunedUnknownRuns VALUES('run-a',100,'node',$1,'2099-01-01')",
                [start],
              );
              if (!retained)
                await sql(
                  "INSERT INTO CronStatRetention VALUES(1,'2099-01-01')",
                );
              writeExit('run-a', 0, null, start + 1200);
              await replay();
              await replay();
            },
            async (r) => {
              assert.equal(r.daily.length, Number(retained));
              assert.equal(r.trigger.length, 0);
            },
          );
        }
      },
    );

    await t.test(
      'Real Linux supervisor distinguishes a closed gate from an actual exit, including rollback, stale proofs and cancellation',
      async () => {
        const { systemOwner } = base('./back/cron/execution/cronProcess');
        const { createHash } = require('node:crypto');
        const supervisor = path.join(root, 'shell', 'cron-command.py');
        for (const mode of [
          'live',
          'valid',
          'rollback',
          'cancelled',
          'stale',
          'absent',
          'started',
          'exit',
        ]) {
          await reset();
          await seed('run-a', mode === 'cancelled');
          const child = spawn(
            'python3',
            [
              '-I',
              '-S',
              supervisor,
              'exit 17',
              String(process.pid),
              receiptPath('run-a'),
              process.execPath,
              path.join(root, 'back/shared/managedExit.cjs'),
            ],
            {
              env: { ...process.env, QL_TRIGGER_ID: 'run-a' },
              stdio: ['pipe', 'ignore', 'inherit'],
            },
          );
          children.add(child);
          await once(child, 'spawn');
          const owner = systemOwner(child.pid);
          const proof = path.join(
            exits,
            '.unstarted.run-a.' +
              createHash('sha256').update(owner).digest('hex'),
          );
          await sql(
            "UPDATE CronTriggers SET owner='http',source='manual',command_identity=$1,reason='restart' WHERE id='run-a'",
            [owner],
          );
          await sql(
            "UPDATE Crontabs SET queued_token='held',pid=$1 WHERE id=100",
            [child.pid],
          );
          await sql(
            "INSERT INTO CronManualSubmissions(trigger_id,token,snapshot) VALUES('run-a','held','{}')",
          );
          await sql(
            "INSERT INTO CronConcurrencyLeases(trigger_id,token,owner,command_identity) VALUES('run-a','test-lease','http',$1)",
            [owner],
          );
          if (mode === 'live') {
            await fs.writeFile(proof, '');
            assert.equal((await native()).requeued, 0);
            assert.equal((await snapshot()).trigger[0].state, 'running');
            await fs.unlink(proof);
          }
          const closed = once(child, 'close');
          child.stdin.end(mode === 'exit' ? 'run\n' : '');
          assert.equal((await closed)[0], mode === 'exit' ? 17 : 125);
          children.delete(child);
          if (mode === 'exit') {
            const published = JSON.parse(
              await fs.readFile(receiptPath('run-a'), 'utf8'),
            );
            await native();
            await native();
            const result = await snapshot();
            assert.equal(result.trigger[0].exit_code, 17);
            assert.equal(result.trigger[0].finished_at, published.time);
            assert.equal(result.daily[0].fail_count, 1);
            continue;
          }
          await fs.access(proof);
          if (mode === 'absent') await fs.unlink(proof);
          if (mode === 'stale')
            await fs.rename(
              proof,
              path.join(exits, '.unstarted.run-a.' + '0'.repeat(64)),
            );
          if (mode === 'started')
            await sql('UPDATE CronTriggers SET command_started_at=started_at');
          if (mode === 'rollback') {
            await sql(
              "CREATE TRIGGER prevent_resume BEFORE UPDATE OF state ON CronTriggers BEGIN SELECT RAISE(ABORT,'interrupted'); END",
            );
            try {
              await assert.rejects(native, /exit recovery failed/);
            } finally {
              await sql('DROP TRIGGER prevent_resume');
            }
            assert.equal((await snapshot()).trigger[0].state, 'running');
            await fs.access(proof);
            assert.equal(
              (await sql('SELECT * FROM CronConcurrencyLeases')).length,
              1,
            );
          }
          const resume = ['live', 'valid', 'rollback'].includes(mode);
          assert.equal((await native()).requeued, Number(resume));
          assert.equal((await native()).requeued, 0);
          const result = await snapshot();
          assert.equal(
            result.trigger[0].state,
            resume ? 'queued' : mode === 'cancelled' ? 'stopped' : 'unknown',
            mode,
          );
          if (resume) {
            assert.equal(result.trigger[0].started_at, null);
            assert.equal(result.task[0].status, 3);
            assert.equal(
              (await sql('SELECT * FROM CronConcurrencyLeases')).length,
              0,
            );
            await assert.rejects(fs.stat(proof), { code: 'ENOENT' });
          }
          assert.equal(result.daily.length, Number(mode === 'cancelled'));
        }
      },
    );
    await t.test(
      'Stop acknowledgement waits for descendant verification before booking a cancelled run',
      async () => {
        await reset();
        await seed('run-a', true);
        await sql(
          "INSERT INTO CronStopRequests(instance_id,cron_id,pid,targets,signalled) VALUES(301,100,47,'[]',1)",
        );
        writeExit('run-a', null, 'SIGTERM', start + 1999);
        await assert.rejects(native, /unresolved/);
        const pending = await snapshot();
        assert.equal(pending.trigger[0].state, 'running');
        assert.equal(pending.daily.length, 0);
        assert.equal(
          (await sql('SELECT stop_exit_verified FROM CronTriggers'))[0]
            .stop_exit_verified,
          1,
        );
        await sql('DELETE FROM CronStopRequests');
        await native();
        await native();
        const r = await snapshot();
        assert.equal(r.trigger[0].state, 'stopped');
        assert.equal(r.trigger[0].finished_at, start + 1999);
        assert.equal(r.daily[0].run_count, 1);
        assert.equal(r.daily[0].fail_count, 0);
        assert.equal(r.daily[0].success_count, 0);
      },
    );
    await t.test(
      'A guarded legacy capture needs both an intact digest and a matching observation',
      async () => {
        for (const valid of [false, true]) {
          await reset();
          await seed();
          await sql(
            "INSERT INTO CronExitObservations(trigger_id,outcome,finished_at) VALUES('run-a','7',$1)",
            [start + 2100],
          );
          const data = JSON.stringify({
            code: 7,
            signal: null,
            time: start + 2100,
          });
          const hash = require('node:crypto')
            .createHash('sha256')
            .update(JSON.stringify(['run-a', 7, null, start + 2100]))
            .digest('hex')
            .slice(0, 32);
          const file = path.join(
            dbDir,
            '.pending.run-a.l-' +
              (valid ? hash : 'a'.repeat(32)) +
              '-' +
              'b'.repeat(24),
          );
          await fs.writeFile(file, data);
          if (valid) {
            await native();
            assert.equal((await snapshot()).daily[0].fail_count, 1);
            await assert.rejects(fs.stat(file), { code: 'ENOENT' });
          } else {
            await assert.rejects(native, /unresolved/);
            assert.equal((await snapshot()).daily.length, 0);
            assert.equal(await fs.readFile(file, 'utf8'), data);
          }
        }
      },
    );
    await t.test(
      'SIGKILL with a pending SQLite commit preserves evidence for a concurrent retry',
      async () => {
        await reset();
        await seed();
        writeExit('run-a', 0, null, start + 1234);
        const before = await snapshot();
        await sequelize.transaction(
          { type: 'DEFERRED' },
          async (transaction) => {
            await sequelize.query('SELECT * FROM CronTriggers', {
              transaction,
            });
            const child = spawn(binary, ['--recover-exits', db], {
              stdio: 'ignore',
            });
            children.add(child);
            await until(
              async () =>
                (await fs.stat(db + '-journal').catch(() => null))?.size > 0,
              'rollback journal',
              1700,
            );
            await stop(child);
            assert.equal(child.signalCode, 'SIGKILL');
          },
        );
        assert.deepEqual(await snapshot(), before);
        await fs.stat(receiptPath('run-a'));
        await Promise.all([native(), native()]);
        const settled = await snapshot();
        assert.equal(settled.daily[0].run_count, 1);
        assert.equal(settled.instance[0].status, 1);
        writeExit('run-a', 0, null, start + 1234);
        await native();
        assert.deepEqual(await snapshot(), settled);
        assert.deepEqual(await fs.readdir(exits), []);
      },
    );
    await t.test(
      'Storage rollback keeps replay and pruning atomic',
      async () => {
        await reset();
        await seed();
        writeExit('run-a', 0, null, start + 1234);
        const panel = await spawnPanel(1, false);
        const clean = async () => {
          const r = await panel.call('system/storage-retention/cleanup', {
            runningInstanceRetentionDays: 7,
            cronStatRetentionDays: 30,
            confirmation: 'CLEAN',
          });
          await r.text();
          return r.status;
        };
        const before = await snapshot();
        await sql(
          "CREATE TRIGGER reject_prune BEFORE DELETE ON CronTriggers BEGIN SELECT RAISE(ABORT,'rollback'); END",
        );
        try {
          assert.equal(await clean(), 500);
        } finally {
          await sql('DROP TRIGGER reject_prune');
        }
        assert.deepEqual(await snapshot(), before);
        await fs.stat(receiptPath('run-a'));
        assert.equal(await clean(), 200);
        const result = await snapshot();
        assert.equal(result.trigger.length, 0);
        assert.equal(result.daily[0].run_count, 1);
        assert.deepEqual(await fs.readdir(exits), []);
        await stop(panel.child);
      },
    );
    await t.test(
      'Corrupt or uncorroborated evidence cannot claim a successful exit',
      async () => {
        for (const raw of [
          'broken',
          JSON.stringify({ code: 0, signal: null, time: start + 1000 }),
        ]) {
          await reset();
          await seed();
          await fs.writeFile(receiptPath('run-a'), raw);
          await assert.rejects(native, /unresolved/);
          const result = await snapshot();
          assert.equal(result.daily.length, 0);
          assert.equal(result.trigger[0].exit_pending, 1);
          assert.equal(await fs.readFile(receiptPath('run-a'), 'utf8'), raw);
        }
      },
    );
    await t.test(
      'Real mTLS scheduler restores accepted work, invalidates readiness on disconnect and replaces even an empty snapshot',
      async () => {
        await reset();
        await seed();
        writeExit('run-a', 0, null, start + 2321);
        const { GrpcServerService } = base('./back/services/grpc');
        const config = base('./back/config').default;
        const { CronService } = base('./back/protos/cron');
        const { nodeCron, makeCommand } = base(
          './back/cron/scheduling/cronScheduling',
        );
        const decode = CronService.addCron.requestDeserialize,
          requests = [];
        CronService.addCron.requestDeserialize = (bytes) => {
          const request = decode(bytes);
          requests.push(request);
          return request;
        };
        t.after(() => {
          CronService.addCron.requestDeserialize = decode;
        });
        const limit = base('./back/cron/execution/cronLimit').default;
        const rule = '0 0 1 1 *';
        const slot = base('./back/cron/identity').slotId('101', 0, rule, now);
        await fs.writeFile(
          path.join(dir, 'bin', 'task'),
          '#!/bin/sh\nprintf "%s\\n" "$QL_TRIGGER_ID" >> "$QL_DIR/events"\nexit 0\n',
          { mode: 0o700 },
        );
        process.env.PATH = path.join(dir, 'bin') + ':' + process.env.PATH;
        for (const [id, schedule] of [
          [101, rule],
          [102, 'not-a-cron'],
          [103, '@boot'],
          [104, '@once'],
        ]) {
          await CrontabModel.create({
            id,
            command: 'probe',
            schedule,
            name: 'fixture-' + id,
            isDisabled: 0,
            status: 1,
            saved: 0,
            recovery_from: now - 1000,
            ...(id === 101
              ? {
                  extra_schedules: [{ schedule: '0 0 2 1 *' }],
                  task_before: "echo 'ok'; \n\necho ready",
                  task_after: 'echo done',
                  work_dir: "test dir's",
                  log_name: 'tmp/a test.log',
                  catchup_seconds: 0,
                  skip_if_pending: true,
                  max_queue_wait: 3600,
                }
              : {}),
          });
        }
        await sql(
          "INSERT INTO CronTriggers(id,cron_id,source,state,reason,resume_pending,scheduled_at,observed_at,queued_at,finished_at) VALUES($1,101,'node','skipped','restart',1,$2,$2,$2,$2)",
          [slot, now],
        );
        // Build the Node reference from the committed input, before recovery
        // starts changing the same database. Verify the stored JSON separately.
        const planned = await CrontabModel.findByPk(101);
        assert.deepEqual(planned.extra_schedules, [{ schedule: '0 0 2 1 *' }]);
        const expected = nodeCron(planned, makeCommand(planned));
        grpc = new GrpcServerService();
        const port = await grpc.initialize();
        config.grpcPort = port;
        const lock = path.join(dir, 'config', 'crontab.list.scheduler.lock');
        await fs.mkdir(lock);
        const panel = await spawnPanel(port);
        assert.equal(await panel.health(), 503);
        assert.equal(scheduleStacks.size, 0);
        await fs.rmdir(lock);
        await until(
          async () => (await panel.health()) === 200,
          'first valid registration',
        );
        assert.deepEqual([...scheduleStacks.keys()], ['101']);
        assert.equal(scheduleStacks.get('101').length, 2);
        assert.equal(limit.cronConcurrency, 2);
        assert.deepEqual(requests.at(-1), {
          replace: true,
          crons: [expected],
        });
        const [stored] = await sql(
          'SELECT CAST(extra_schedules AS TEXT) AS schedules FROM Crontabs WHERE id=101',
        );
        assert.deepEqual(JSON.parse(stored.schedules), planned.extra_schedules);
        assert.equal(
          (
            await sql(
              'SELECT count(*) AS n FROM CronPlanRules WHERE until IS NULL',
            )
          )[0].n,
          2,
        );
        assert.deepEqual(
          (
            await sql(
              'SELECT id FROM Crontabs WHERE saved=1 AND id>100 ORDER BY id',
            )
          ).map((x) => x.id),
          [101],
        );
        assert.equal(
          (await sql("SELECT counted FROM CronTriggers WHERE id='run-a'"))[0]
            .counted,
          1,
        );
        const [run] = await until(async () => {
          const rows = await sql(
            'SELECT state,counted FROM CronTriggers WHERE id=$1',
            [slot],
          );
          return rows[0].counted && rows;
        }, 'accepted work to finish');
        assert.equal(run.state, 'finished');
        const events = () => fs.readFile(path.join(dir, 'events'), 'utf8');
        assert.equal(await events(), slot + '\n');
        grpc.getServer().forceShutdown();
        grpc = undefined;
        cancelTimers();
        await until(
          async () => (await panel.health()) === 503,
          'health to expire',
        );
        await system.update({ info: { cronConcurrency: 3 } });
        grpc = new GrpcServerService();
        assert.equal(await grpc.initialize(), port);
        await until(
          async () => (await panel.health()) === 200,
          're-registration',
        );
        assert.equal(limit.cronConcurrency, 3);
        assert.equal(scheduleStacks.get('101').length, 2);
        await stop(panel.child);
        await sql('UPDATE Crontabs SET isDisabled=1');
        const replacement = await spawnPanel(port);
        await until(
          async () => (await replacement.health()) === 200,
          'empty replacement',
        );
        assert.equal(scheduleStacks.size, 0);
        assert.deepEqual(requests.at(-1), { replace: true, crons: [] });
        assert.equal(
          (
            await sql(
              'SELECT count(*) AS n FROM CronPlanRules WHERE until IS NULL',
            )
          )[0].n,
          0,
        );
        assert.equal(await events(), slot + '\n');
        assert.equal(
          (
            await sql(
              'SELECT sum(run_count) AS n FROM CrontabStats WHERE ref_id=101',
            )
          )[0].n,
          1,
        );
        await stop(replacement.child);
      },
    );
  },
);
