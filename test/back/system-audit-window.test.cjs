const assert = require('node:assert/strict');
const test = require('node:test');
const load = require('../helpers/load-security-module.cjs');
const { AnomalyPage } = require('../../back/cron/queries/scheduleAnomalies');
const minute = 60000;
const day = new Date(2026, 10, 16).getTime();
const zone = Intl.DateTimeFormat().resolvedOptions().timeZone;

function fixture(plans, receipts = []) {
  const state = { plans, receipts, cutoff: day };
  const db = {
    transaction: async (_, work) => work({}),
    query: async (sql) =>
      sql.includes('FROM CronSystemPlans') ? state.plans : state.receipts,
  };
  const { systemScheduleAudit } = load(
    'back/cron/scheduling/systemScheduleAudit.ts',
    {
      '../../data/executionModels': {
        executionModel: () => ({
          findAll: async () => [{ cutoff: state.cutoff }],
        }),
      },
    },
  );
  return {
    state,
    audit: (at, details) => systemScheduleAudit(db, day, at, details),
  };
}

function plan(id, rules, staged = day - 2 * minute, confirmed = staged) {
  return { id, rules: JSON.stringify(rules), staged, confirmed, zone };
}

test('many inactive rules preserve active counts, recent ordering and anomaly pagination', async () => {
  const inactive = Array.from({ length: 500 }, (_, i) => ({
    id: 100 + i,
    schedule: '0 0 1 1 *',
  }));
  const active = Array.from({ length: 51 }, (_, i) => ({
    id: i + 1,
    schedule: '* * * * *',
    name: `task ${i + 1}`,
  }));
  const { audit } = fixture([plan(1, [...inactive, ...active])]);
  const page = new AnomalyPage('missing', 2);
  const now = day + 3 * minute + 6000;
  const result = await audit(now, page);
  assert.equal(result.expected, 204);
  assert.equal(result.missing, 153);
  assert.equal(result.awaiting, 51);
  assert.equal(result.partial, false);
  assert.deepEqual(
    result.recent.map((r) => r.task),
    active.slice(0, 25).map((r) => r.id),
  );
  assert.ok(result.recent.every((r) => r.time === day + 3 * minute));
  const second = page.result();
  assert.equal(second.total, 153);
  assert.deepEqual(
    second.rows.map((r) => [r.time, r.task]),
    active.slice(25, 50).map((r) => [day, r.id]),
  );
  const repeated = new AnomalyPage('missing', 2, second.revision);
  assert.deepEqual(await audit(now, repeated), result);
  assert.deepEqual(repeated.result(), second);
});

test('staging and later confirmation both change the possible task window', async () => {
  const { audit } = fixture([
    plan(1, [{ id: 7, schedule: '* * * * *', name: 'old' }]),
    plan(
      2,
      [{ id: 3, schedule: '* * * * *', name: 'new' }],
      day + minute + 3000,
      day + 2 * minute + 2000,
    ),
  ]);
  const page = new AnomalyPage('missing', 1);
  const result = await audit(day + 5 * minute + 6000, page);
  assert.equal(result.expected, 3);
  assert.equal(result.missing, 2);
  assert.equal(result.awaiting, 1);
  assert.equal(result.switchSlots, 6);
  assert.equal(result.partial, true);
  assert.deepEqual(
    page.result().rows.map((r) => [r.time - day, r.task, r.name]),
    [
      [0, 7, 'old'],
      [4 * minute, 3, 'new'],
    ],
  );
  assert.deepEqual(
    result.recent.filter((r) => r.time >= day + 4 * minute).map((r) => r.task),
    [3, 3],
  );
});

test('task windows are local to one audit and retain foreign-zone uncertainty and unmatched receipts', async () => {
  const row = plan(1, [{ id: 1, schedule: '* * * * *', name: 'first' }]);
  row.zone = 'not-the-server-zone';
  const { state, audit } = fixture(
    [row],
    [
      {
        id: 'unmatched',
        cron_id: 99,
        system_rule: '* * * * *',
        system_dispatch_at: day,
        observed_at: day,
        state: 'skipped',
        launched: 0,
        reason: 'disabled',
        log_path: null,
      },
    ],
  );
  const now = day + 2 * minute + 6000;
  const uncertain = await audit(now);
  assert.equal(uncertain.partial, true);
  assert.equal(uncertain.expected, 0);
  assert.equal(uncertain.actualSkips, 1);
  assert.equal(uncertain.unmatched, 1);
  state.plans = [
    plan(1, [{ id: 2, schedule: '* * * * *', name: 'replacement' }]),
  ];
  const changed = await audit(now);
  assert.equal(changed.partial, false);
  assert.equal(changed.expected, 3);
  assert.ok(
    changed.recent.every((r) => r.task === 2 && r.name === 'replacement'),
  );
  const details = new AnomalyPage('skipped', 1);
  await audit(now, details);
  assert.deepEqual(
    details.result().rows.map((r) => r.trigger),
    ['unmatched'],
  );
});
