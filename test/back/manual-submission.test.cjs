const test = require('node:test');
const assert = require('node:assert/strict');
const {
  serializeManualSubmission,
} = require('../../back/shared/manualSubmission');
const deferred = () => {
  let resolve;
  const promise = new Promise((r) => {
    resolve = r;
  });
  return { promise, resolve };
};

test('submission writes are FIFO per database and a rollback releases subsequent requests', async () => {
  const db = {};
  const gate = deferred();
  const started = [];
  let active = 0;
  let peak = 0;
  const results = Array.from({ length: 32 }, (_, i) =>
    serializeManualSubmission(db, async () => {
      started.push(i);
      peak = Math.max(peak, ++active);
      try {
        if (i === 0) await gate.promise;
        if (i === 5) throw new Error('rolled back');
        await new Promise((resolve) => setImmediate(resolve));
        return i;
      } finally {
        active--;
      }
    }),
  );
  const settled = Promise.allSettled(results);
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(started, [0]);
  gate.resolve();
  const values = await settled;
  assert.equal(peak, 1);
  assert.deepEqual(
    started,
    Array.from({ length: 32 }, (_, i) => i),
  );
  for (const [i, result] of values.entries()) {
    if (i === 5) assert.match(result.reason.message, /rolled back/);
    else assert.deepEqual(result, { status: 'fulfilled', value: i });
  }
  assert.equal(await serializeManualSubmission(db, async () => 99), 99);
});

test('separate databases progress independently and synchronous failure does not poison the queue', async () => {
  const a = {},
    b = {};
  const gate = deferred();
  const first = serializeManualSubmission(a, async () => {
    await gate.promise;
    return 'a';
  });
  assert.equal(await serializeManualSubmission(b, async () => 'b'), 'b');
  gate.resolve();
  assert.equal(await first, 'a');
  await assert.rejects(
    serializeManualSubmission(a, () => {
      throw new Error('before transaction');
    }),
    /before transaction/,
  );
  assert.equal(
    await serializeManualSubmission(a, async () => 'recovered'),
    'recovered',
  );
});

test('expired pending submissions never open a transaction and later submissions can recover', async () => {
  let now = 0;
  const load = require('../helpers/load-security-module.cjs');
  const { serializeManualSubmission: enqueue } = load(
    'back/shared/manualSubmission.ts',
    {
      perf_hooks: { performance: { now: () => now } },
    },
  );
  const db = {},
    gate = deferred();
  let opened = 0;
  const first = enqueue(db, async () => {
    opened++;
    await gate.promise;
    return 'committed';
  });
  const waiting = Array.from({ length: 32 }, () =>
    enqueue(db, async () => {
      opened++;
    }),
  );
  const results = Promise.allSettled(waiting);
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(opened, 1);
  now = 15000;
  gate.resolve();
  assert.equal(await first, 'committed');
  assert.ok(
    (await results).every(
      (x) => x.status === 'rejected' && x.reason.status === 503,
    ),
  );
  assert.equal(opened, 1);
  assert.equal(await enqueue(db, async () => 'recovered'), 'recovered');
});

test('submission writes serialize a real SQLite writer and rollback never blocks the next request', async (t) => {
  const fs = require('node:fs/promises');
  const os = require('node:os');
  const path = require('node:path');
  const { Sequelize, Transaction, QueryTypes } = require('sequelize');
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-write-fifo-'));
  const db = new Sequelize({
    dialect: 'sqlite',
    storage: path.join(root, 'db.sqlite'),
    logging: false,
    retry: { max: 0 },
  });
  t.after(async () => {
    await db.close();
    await fs.rm(root, { recursive: true, force: true });
  });
  db.addHook('beforeQuery', (_, query) =>
    query.connection.configure('busyTimeout', 0),
  );
  await db.query('CREATE TABLE counter(value INTEGER NOT NULL)');
  await db.query('INSERT INTO counter VALUES (0)');
  const order = [];
  const results = await Promise.allSettled(
    Array.from({ length: 24 }, (_, i) =>
      serializeManualSubmission(db, () =>
        db.transaction(
          { type: Transaction.TYPES.IMMEDIATE },
          async (transaction) => {
            order.push(i);
            await db.query('UPDATE counter SET value=value+1', { transaction });
            await new Promise((resolve) => setImmediate(resolve));
            if (i === 7) throw new Error('rollback');
          },
        ),
      ),
    ),
  );
  assert.deepEqual(
    order,
    Array.from({ length: 24 }, (_, i) => i),
  );
  assert.equal(results.filter((x) => x.status === 'fulfilled').length, 23);
  assert.match(results[7].reason.message, /rollback/);
  assert.deepEqual(
    await db.query('SELECT value FROM counter', { type: QueryTypes.SELECT }),
    [{ value: 23 }],
  );
});
