const assert = require('node:assert/strict');
const test = require('node:test');
const load = require('../helpers/load-security-module.cjs');
const { AnomalyPage } = require('../../back/cron/queries/scheduleAnomalies');

test('plan decoding follows the effective window while preserving pending unions, names and fresh reads', async () => {
  const day = new Date(2026, 10, 16).getTime();
  const minute = 60000;
  const zone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  const reads = new Set();
  const data = [
    {
      id: 1,
      staged: day - 2 * minute,
      confirmed: day - 2 * minute,
      name: 'first',
    },
    {
      id: 2,
      staged: day + 3000,
      confirmed: day + minute + 2000,
      name: 'second',
    },
    {
      id: 3,
      staged: day + 2 * minute + 3000,
      confirmed: day + 3 * minute + 3000,
      name: 'third',
    },
  ];
  const plans = data.map((row) => ({
    id: row.id,
    staged: row.staged,
    confirmed: row.confirmed,
    zone,
    get rules() {
      reads.add(row.id);
      return JSON.stringify([
        { id: 7, schedule: 'superseded', name: 'superseded' },
        { id: 7, schedule: row.name, name: row.name },
      ]);
    },
  }));
  const db = {
    transaction: async (_, work) => work({}),
    query: async (sql) => (sql.includes('FROM CronSystemPlans') ? plans : []),
  };
  let firstWindow = true;
  const { systemScheduleAudit } = load(
    'back/cron/scheduling/systemScheduleAudit.ts',
    {
      '../../data/executionModels': {
        executionModel: () => ({ findAll: async () => [{ cutoff: day }] }),
      },
      './scheduleAudit': {
        blockSize: 3600000,
        blockSlots: (schedule) => {
          assert.notEqual(
            schedule,
            'superseded',
            'last duplicate task rule wins',
          );
          if (firstWindow) {
            firstWindow = false;
            assert.equal(
              reads.has(3),
              false,
              'a later plan must not be decoded before its window',
            );
          }
          return Array.from({ length: 60 }, (_, i) => day + i * minute);
        },
      },
    },
  );
  const page = new AnomalyPage('missing', 1);
  const result = await systemScheduleAudit(
    db,
    day,
    day + 6 * minute + 6000,
    page,
  );
  assert.equal(result.switchSlots, 5);
  assert.equal(result.expected, 2);
  assert.equal(result.missing, 1);
  assert.equal(result.awaiting, 1);
  assert.equal(result.confirmedAt, data[2].confirmed);
  assert.equal(result.pending, false);
  assert.deepEqual(
    page.result().rows.map((row) => [row.time, row.name, row.rule]),
    [[day + 5 * minute, 'third', 'third']],
  );
  data[2].name = 'changed';
  reads.clear();
  firstWindow = true;
  const refreshed = await systemScheduleAudit(db, day, day + 6 * minute + 6000);
  assert.equal(refreshed.expected, result.expected);
  assert.ok(
    refreshed.recent
      .filter((row) => row.time >= day + 5 * minute)
      .every((row) => row.name === 'changed'),
  );
});
