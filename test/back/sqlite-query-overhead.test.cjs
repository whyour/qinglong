const assert = require('node:assert/strict');
const test = require('node:test');
const { Sequelize, DataTypes, QueryTypes } = require('sequelize');

// Exercise the installed, patched driver so dependency upgrades cannot silently
// restore successful-query stack formatting or alter model parsing/error data.
test('SQLite successful queries do not format error stacks', async () => {
  const db = new Sequelize('sqlite::memory:', { logging: false });
  try {
    await db.authenticate();
    const original = Error.prepareStackTrace;
    let formatted = 0;
    Error.prepareStackTrace = (error, frames) => {
      formatted++;
      return original ? original(error, frames) : String(error);
    };
    try {
      for (let i = 0; i < 20; i++) {
        assert.deepEqual(
          await db.query('SELECT $value AS value', {
            bind: { value: i },
            type: QueryTypes.SELECT,
          }),
          [{ value: i }],
        );
      }
      assert.equal(formatted, 0);
    } finally {
      Error.prepareStackTrace = original;
    }
  } finally {
    await db.close();
  }
});

test('SQLite raw selects skip metadata while ORM preserves dates and booleans', async () => {
  const db = new Sequelize('sqlite::memory:', { logging: false });
  const Row = db.define(
    'Row',
    {
      enabled: DataTypes.BOOLEAN,
      at: DataTypes.DATE,
    },
    { timestamps: false },
  );
  try {
    await db.sync();
    const at = new Date('2026-11-25T00:00:00Z');
    await Row.create({ enabled: true, at });
    const connection = await db.connectionManager.getConnection();
    const original = connection.all;
    const statements = [];
    connection.all = function (sql, ...args) {
      statements.push(sql);
      return original.call(this, sql, ...args);
    };
    try {
      const raw = await Row.findAll({ raw: true });
      assert.equal(raw[0].enabled, 1);
      assert.equal(typeof raw[0].at, 'string');
      assert.equal(
        statements.filter((sql) => /PRAGMA table_info/i.test(sql)).length,
        0,
      );
      const [row] = await Row.findAll();
      assert.equal(row.enabled, true);
      assert.equal(row.at.toISOString(), at.toISOString());
      assert.ok(statements.some((sql) => /PRAGMA table_info/i.test(sql)));
    } finally {
      connection.all = original;
    }
  } finally {
    await db.close();
  }
});

test('SQLite failures preserve caller stack, SQL and rollback semantics', async () => {
  const db = new Sequelize('sqlite::memory:', { logging: false });
  try {
    await db.query('CREATE TABLE writes (id INTEGER PRIMARY KEY)');
    await db.query('INSERT INTO writes VALUES (1)');
    await assert.rejects(
      db.transaction(async (transaction) => {
        await db.query('INSERT INTO writes VALUES (2)', { transaction });
        await db.query('INSERT INTO writes VALUES (1)', { transaction });
      }),
      (error) => {
        assert.equal(error.name, 'SequelizeUniqueConstraintError');
        assert.equal(error.sql, 'INSERT INTO writes VALUES (1)');
        assert.match(error.stack, /sqlite-query-overhead\.test\.cjs/);
        assert.equal(error.original.code, 'SQLITE_CONSTRAINT');
        return true;
      },
    );
    assert.deepEqual(
      await db.query('SELECT id FROM writes', { type: QueryTypes.SELECT }),
      [{ id: 1 }],
    );
    await assert.rejects(db.query('SELECT * FROM missing_table'), (error) => {
      assert.equal(error.name, 'SequelizeDatabaseError');
      assert.match(error.stack, /sqlite-query-overhead\.test\.cjs/);
      assert.match(error.original.message, /no such table/);
      return true;
    });
  } finally {
    await db.close();
  }
});
