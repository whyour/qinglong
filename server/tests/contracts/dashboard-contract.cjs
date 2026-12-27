// Differential reads use identical plan windows. Only current-clock fields
// vary between requests. Writes reset the fixture before changing owners.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { createHash, randomUUID } = require('node:crypto');
const { setTimeout: sleep } = require('node:timers/promises');
const test = require('node:test');
const root = '/api/dashboard/';
const slot = (id, index, rule, time) =>
  createHash('sha256')
    .update(JSON.stringify([String(id), index, rule, time]))
    .digest('hex');

module.exports = async function dashboard(
  t,
  { dir, node, rust, call, token, db },
  mark,
) {
  const both = [node, rust];
  const fetchData = async (addr, name) => {
    const r = await call(addr, root + name, 'GET', undefined, token);
    assert.equal(r.status, 200, name + ' status ' + r.status);
    assert.equal(r.body.code, 200, name);
    return r.body.data;
  };
  const readBoth = async (name) => [
    await fetchData(node, name),
    await fetchData(rust, name),
  ];
  const done = (name) => mark('GET ' + root + name, 'matched');
  await t.test(
    'runtime queue, diagnostics, tie order, truncation and active instances',
    async () => {
      const now = Date.now();
      const insert = db.prepare(
        "INSERT INTO CronTriggers(id,cron_id,source,state,queued_at,observed_at,queue_context,queue_live_context) VALUES(?,?,'manual','queued',?,?,?,?)",
      );
      try {
        for (let i = 27; i >= 0; i--)
          insert.run(
            'wait-test-' + String(i).padStart(2, '0'),
            i % 2 ? 53 : 991,
            now - 15000 + Math.floor(i / 2),
            now - 15000,
            '{"limit":2}',
            '{"occupied":2}',
          );
        const id = db
          .prepare(
            "INSERT INTO RunningInstances(cron_id,status,pid,started_at,log_path,createdAt,updatedAt) VALUES(53,0,8675309,?,'test/runtime.log',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
          )
          .run(Math.floor(now / 1000) - 30).lastInsertRowid;
        const values = await readBoth('runtime');
        for (const v of values) {
          assert.equal(v.queuedCount, 28);
          assert.equal(v.queuedTasks, 2);
          assert.equal(v.oldestQueued.length, 25);
          assert.equal(v.oldestQueued[0].id, 'wait-test-00');
          assert.equal(v.oldestQueued[0].name, '#991');
          assert.equal(v.oldestQueued[1].name, 'test-task');
          assert.equal(v.runningCount, 1);
          assert.equal(v.running[0].instanceId, id);
          assert.ok(
            v.running[0].elapsed >= 30 &&
              v.running[0].elapsed <= Math.ceil((Date.now() - now) / 1000) + 31,
          );
          delete v.running[0].elapsed;
        }
        assert.deepEqual(...values);
      } finally {
        db.exec(
          "DELETE FROM RunningInstances WHERE pid=8675309; DELETE FROM CronTriggers WHERE id LIKE 'wait-test-%'",
        );
      }
      const idle = await readBoth('runtime');
      assert.deepEqual(...idle);
      assert.equal(idle[1].queuedCount, 0);
      done('runtime');
    },
  );
  await t.test(
    'system compares actual quota, memory and live counters in common units',
    async () => {
      const [a, b] = await readBoth('system');
      assert.deepEqual(Object.keys(a).sort(), Object.keys(b).sort());
      for (const key of [
        'cpus',
        'memTotal',
        'platform',
        'hostMemory',
        'hostCpus',
      ])
        assert.equal(b[key], a[key], key);
      for (const v of [a, b]) {
        assert.equal(v.cpus, 1);
        assert.equal(v.memTotal, Number(process.env.QL_TEST_MEMORY) * 1048576);
        assert.ok(v.memFree >= 0 && v.memFree <= v.memTotal);
        assert.equal(
          v.memUsagePercent,
          ((1 - v.memFree / v.memTotal) * 100).toFixed(1),
        );
        assert.ok(
          v.heapTotal > 0 && v.heapUsed >= 0 && v.heapUsed <= v.heapTotal,
        );
        assert.ok(v.uptime >= 0 && Number.isInteger(v.uptime));
        assert.ok(
          v.loadAvg.length === 3 &&
            v.loadAvg.every((n) => n >= 0 && Number.isFinite(n)),
        );
      }
      done('system');
    },
  );
  await t.test(
    'plan coverage, percentile evidence, system switches, paging and revision resets',
    async () => {
      let at = Date.now() - 8000;
      if (at - new Date(at).setHours(0, 0, 0, 0) < 600000) at -= 900000;
      const tick = Math.floor(at / 60000) * 60000 - 120000;
      const first = tick - 180000;
      const rule = '* * * * * *';
      const system = '* * * * *';
      const old = db
        .prepare('SELECT since FROM CronPlanCoverage WHERE id=1')
        .get();
      const rows = [];
      const insert = db.prepare(
        'INSERT INTO CronTriggers(id,cron_id,source,state,observed_at,scheduled_at,system_rule,system_dispatch_at,command_started_at,script_started_at,queued_at,dequeued_at,reason,log_path) VALUES(?,53,?,?,?,?,?,?,?,?,?,?,?,?)',
      );
      const log = 'audit-queue.log';
      const file = path.join(dir, 'log', log);
      fs.writeFileSync(file, 'ok');
      const sample = (i, state, source = 'node') => {
        const time = first + i * 1000;
        const id = slot(53, 37, rule, time);
        const started = state === 'finished';
        insert.run(
          id,
          source,
          state,
          time + 100 + i,
          time,
          null,
          null,
          started ? time + 900 : null,
          started ? time + 1200 : null,
          started ? time + 300 : null,
          started ? time + 500 : null,
          state === 'skipped' ? 'disabled' : null,
          started ? null : log,
        );
        rows.push(id);
      };
      try {
        db.prepare(
          'INSERT OR REPLACE INTO CronPlanCoverage(id,since) VALUES(1,?)',
        ).run(first - 1);
        db.prepare(
          "INSERT INTO CronPlanRules(cron_id,rule_index,schedule,zone,since,until) VALUES('53',37,?,'UTC',?,?)",
        ).run(rule, first - 1, first + 39000);
        db.prepare(
          "INSERT INTO CronSystemPlans(id,staged,confirmed,zone,rules) VALUES(93001,?,?,'UTC',?)",
        ).run(
          first - 10000,
          first - 9000,
          JSON.stringify([{ id: 53, schedule: system, name: 'from-plan' }]),
        );
        db.prepare(
          "INSERT INTO CronSystemPlans(id,staged,confirmed,zone,rules) VALUES(93002,?,NULL,'UTC',?)",
        ).run(tick + 60000, JSON.stringify([]));
        sample(0, 'finished');
        sample(1, 'skipped');
        sample(2, 'unknown', 'recovery');
        const compare = async (suffix) => {
          const [a, b] = await readBoth(suffix);
          for (const v of [a, b]) {
            if ('serverNow' in v) {
              assert.ok(v.serverNow >= at && v.serverNow <= Date.now());
              delete v.serverNow;
            }
          }
          assert.deepEqual(b, a, suffix);
          return b;
        };
        const fixed = first + 110000;
        const name = (source, kind, more = '') =>
          'schedule-anomalies?source=' +
          source +
          '&kind=' +
          kind +
          '&at=' +
          fixed +
          more;
        const missing = await compare(name('panel', 'missing'));
        assert.equal(missing.total, 37);
        assert.equal(missing.rows.length, 25);
        assert.equal(missing.summary.audit.waitP95, 200);
        const page = await compare(
          name('panel', 'missing', '&page=2&revision=' + missing.revision),
        );
        assert.equal(page.page, 2);
        assert.equal(page.rows.length, 12);
        sample(3, 'finished');
        const reset = await compare(
          name('panel', 'missing', '&page=2&revision=' + missing.revision),
        );
        assert.equal(reset.changed, true);
        assert.equal(reset.page, 1);
        assert.equal(reset.total, 36);
        for (const kind of ['skipped', 'unconfirmed']) {
          const info = await compare(name('panel', kind));
          assert.equal(info.total, 1);
          assert.equal(info.rows[0].hasLog, true);
        }
        // A legacy crond wrapper must not create receipts after the handoff.
        assert.equal(
          db
            .prepare(
              "INSERT INTO CronTriggers(id,cron_id,source,state,observed_at) VALUES('legacy-fenced',53,'system','skipped',?)",
            )
            .run(tick).changes,
          0,
        );
        const dispatched = db.prepare(
          "INSERT INTO CronTriggers(id,cron_id,source,owner,state,observed_at,system_rule,system_dispatch_at,started_at,command_started_at,reason,log_path) VALUES (?,53,'system','rust-timer',?,?,?,?,?,?,?,?)",
        );
        for (const [id, state, delay] of [
          ['system-audit-run', 'finished', 100],
          ['system-audit-skip', 'skipped', 200],
        ]) {
          const start = state === 'finished' ? tick + 500 : null;
          assert.equal(
            dispatched.run(
              id,
              state,
              tick + delay + 50,
              system,
              tick + delay,
              start,
              start,
              start ? null : 'disabled',
              start ? null : log,
            ).changes,
            1,
          );
          rows.push(id);
        }
        const evidence = db
          .prepare(
            "SELECT cron_id,source,system_rule,system_dispatch_at,observed_at FROM CronTriggers WHERE id IN ('system-audit-run','system-audit-skip') ORDER BY id",
          )
          .all();
        assert.equal(evidence.length, 2, JSON.stringify(evidence));
        assert.ok(
          evidence.every(
            (row) =>
              row.source === 'system' &&
              row.cron_id === 53 &&
              row.system_rule === system &&
              row.observed_at <= at &&
              Math.floor(row.system_dispatch_at / 60000) * 60000 === tick,
          ),
          JSON.stringify({ evidence, tick, at }),
        );
        for (const kind of ['missing', 'skipped', 'unconfirmed']) {
          const info = await compare(
            'schedule-anomalies?source=system&kind=' + kind + '&at=' + at,
          );
          const summary = info.summary.systemAudit;
          const slot = summary.recent.find(
            (s) => s.task === 53 && s.time === tick,
          );
          assert.equal(
            slot?.triggerCount,
            2,
            JSON.stringify({ evidence, tick, summary }),
          );
          assert.equal(summary.duplicates, 1);
          if (kind === 'skipped') assert.equal(info.rows[0].name, 'from-plan');
        }
        assert.equal(
          (
            await compare(
              'schedule-anomalies?source=panel&kind=missing&at=1&live=true',
            )
          ).status,
          'expired',
        );
        for (const suffix of [
          '?source=panel&kind=missing&at=1',
          '?kind=missing&at=1',
          '?source=panel&kind=missing&at=' + at + '&page=0',
        ]) {
          for (const addr of both)
            assert.equal(
              (
                await call(
                  addr,
                  root + 'schedule-anomalies' + suffix,
                  'GET',
                  undefined,
                  token,
                )
              ).status,
              400,
            );
        }
        done('schedule-anomalies');
        // End the open plan before sampling, so different request timestamps can
        // never introduce a new missing slot between the two servers.
        db.prepare(
          'UPDATE CronSystemPlans SET confirmed=staged WHERE id=93002',
        ).run();
        await sleep(1100);
        const values = await readBoth('overview');
        for (const v of values) {
          assert.ok(v.sampledAt >= at && v.serverNow <= Date.now());
          for (const key of ['audit', 'systemAudit']) {
            const audit = v.triggers[key];
            if (!audit) {
              assert.ok(first < new Date().setHours(0, 0, 0, 0));
              continue;
            }
            assert.ok(Math.abs(audit.through + 5000 - v.sampledAt) < 5000);
            delete audit.through;
          }
          delete v.sampledAt;
          delete v.serverNow;
          assert.equal(v.todayRuns, 4);
        }
        assert.deepEqual(...values);
        done('overview');
      } finally {
        for (const id of rows)
          db.prepare('DELETE FROM CronTriggers WHERE id=?').run(id);
        db.exec(
          "DELETE FROM CronSystemPlans WHERE id IN(93001,93002);DELETE FROM CronPlanRules WHERE rule_index=37 AND cron_id='53';DELETE FROM CronPlanCoverage WHERE id=1;",
        );
        if (old)
          db.prepare('INSERT INTO CronPlanCoverage(id,since) VALUES(1,?)').run(
            old.since,
          );
        fs.rmSync(file, { force: true });
      }
    },
  );
  await t.test(
    'shell results use existing identities and settle exactly once',
    async () => {
      const task = 93001;
      const id = 'client-' + randomUUID();
      const wire = 'legacy-system:123456:' + randomUUID();
      const legacy = wire
        .replace('legacy-system:', 'system-cli-')
        .replace(':', '-');
      const stamp = Date.now() - 9000;
      const history = () =>
        db
          .prepare(
            'SELECT id,state,exit_code,finished_at,counted FROM CronTriggers WHERE cron_id=? ORDER BY id',
          )
          .all(task);
      const stats = () =>
        db
          .prepare(
            'SELECT date,run_count,success_count,fail_count,total_time,max_time FROM CrontabStats WHERE ref_id=? ORDER BY date',
          )
          .all(task);
      const clear = () => {
        db.prepare('DELETE FROM CronTriggers WHERE cron_id=?').run(task);
        db.prepare('DELETE FROM CrontabStats WHERE ref_id=?').run(task);
      };
      const results = [];
      for (const addr of both) {
        clear();
        try {
          const post = (body) =>
            call(addr, root + 'record', 'POST', body, token, {
              'x-ql-finished-at': String(stamp),
            });
          const insert = db.prepare(
            "INSERT INTO CronTriggers(id,cron_id,source,state,started_at,observed_at,owner,finished_at,exit_code) VALUES(?,?,'client',?,?,?,?,?,?)",
          );
          for (const key of [id, legacy, 'test-running', 'test-complete']) {
            const finished = key === 'test-complete';
            insert.run(
              key,
              task,
              finished ? 'failed' : 'running',
              stamp - 2500,
              stamp - 2500,
              key === 'test-running' ? 'supervised' : null,
              finished ? stamp : null,
              finished ? 3 : null,
            );
          }
          const resp = [];
          for (const extra of [
            {},
            { trigger_id: 'Bad' },
            { execution_id: id, trigger_id: id },
            { trigger_id: 'test-missing' },
            { trigger_id: id, elapsed: -1 },
            { execution_id: id, code: '0' },
            { execution_id: id, code: 5 },
            { execution_id: wire },
            { trigger_id: 'test-running' },
            { trigger_id: 'test-complete', code: 0 },
          ]) {
            const result = await post({
              ref_id: task,
              code: 1,
              elapsed: '2.5',
              ...extra,
            });
            assert.equal(result.status, 200);
            resp.push(result.body);
          }
          assert.deepEqual(
            resp.map((r) => r.code),
            [200, 400, 400, 500, 400, 200, 200, 200, 200, 200],
          );
          assert.equal(resp[0].data.counted, false);
          const records = history();
          assert.equal(records.find((x) => x.id === id).finished_at, stamp);
          assert.equal(records.find((x) => x.id === 'test-running').counted, 0);
          assert.equal(
            records.find((x) => x.id === 'test-running').state,
            'running',
          );
          const counts = stats();
          assert.equal(counts.length, 1);
          assert.equal(counts[0].run_count, 3);
          assert.equal(counts[0].total_time, 7500);
          assert.equal(counts[0].success_count, 1);
          assert.equal(counts[0].fail_count, 2);
          results.push({ resp, records, counts });
        } finally {
          clear();
        }
      }
      assert.deepEqual(...results);
      mark('POST ' + root + 'record', 'matched');
    },
  );
};
if (require.main === module)
  test('dashboard differential', async (t) => {
    const ctx = await require('./standalone-fixture.cjs')(t);
    const seen = new Set();
    await module.exports(t, ctx, (key) => seen.add(key));
    assert.equal(seen.size, 5);
  });
