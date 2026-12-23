// Use the checked-out Node baseline or the compiled modules in the rollback image.
// Each reference and Rust pair starts from byte-identical SQLite files.
// Align the reference process with the Rust child before SQLite groups local days.
process.env.TZ = 'UTC';
const test = require('node:test');
const assert = require('node:assert/strict');
const { DatabaseSync } = require('node:sqlite');
const { spawn, execFileSync } = require('node:child_process');
const { once } = require('node:events');
const { createRequire } = require('node:module');
const { randomBytes } = require('node:crypto');
const { createInterface } = require('node:readline');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const bin = process.env.QL_SHADOW_BIN;
const base = createRequire(
  path.join(process.env.QL_PANEL_BASELINE_ROOT, 'package.json'),
);
const { Sequelize } = base('sequelize');
const { migrateSchema } = base('./back/data/schemaMigrations');
const schema = fs.readFileSync(
  path.join(__dirname, '../../src/db/sql/panel_schema.sql'),
  'utf8',
);

function volume(t, prior) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ql-volume-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  for (const p of [
    'config/.rust-scheduler',
    'db',
    'static/dist',
    'shell/preload',
    'bin',
  ])
    fs.mkdirSync(path.join(dir, p), { recursive: true });
  fs.writeFileSync(path.join(dir, 'static/dist/index.html'), 'fixture');
  for (const tool of ['node', 'pm2', 'ts-node-transpile-only'])
    fs.writeFileSync(
      path.join(dir, 'bin', tool),
      '#!/bin/sh\ntouch "$QL_DIR/unexpected"\nexit 97\n',
      { mode: 0o700 },
    );
  const account = {
    username: 'fixture',
    password: randomBytes(20).toString('hex'),
  };
  const storage = path.join(dir, 'db/database.sqlite');
  const cache = new DatabaseSync(path.join(dir, 'db/keyv.sqlite'));
  cache.exec('CREATE TABLE keyv(key VARCHAR(255) PRIMARY KEY,value TEXT)');
  cache
    .prepare("INSERT INTO keyv VALUES('keyv:authInfo',?)")
    .run(JSON.stringify({ value: account, expires: null }));
  cache.close();
  const db = new DatabaseSync(storage);
  db.exec(schema);
  db.prepare(
    "INSERT INTO Auths(type,info,createdAt,updatedAt) VALUES('authConfig',?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
  ).run(JSON.stringify(account));
  db.exec(`
    DELETE FROM SchemaMigrations;
    ALTER TABLE Crontabs DROP COLUMN skip_if_pending;
    ALTER TABLE Crontabs DROP COLUMN last_instance_id;
    ALTER TABLE CrontabViews DROP COLUMN filterRelation;
    ALTER TABLE CrontabStats DROP COLUMN untimed_count;
    ALTER TABLE Subscriptions DROP COLUMN proxy;
    ALTER TABLE CronTriggers DROP COLUMN queue_live_context;
    ALTER TABLE CronStopRequests DROP COLUMN namespace_owner;
    ALTER TABLE CronPlanRules DROP COLUMN opened_by;
    DROP TABLE CronBoundExitConflicts;
    CREATE TABLE CronBoundExitConflicts (trigger_id TEXT,outcome TEXT,finished_at INTEGER,other_outcome TEXT,other_finished_at INTEGER);
    INSERT INTO CronBoundExitConflicts VALUES('pair','success',100,'failure',111);
    INSERT INTO CronLegacyExitBookings(trigger_id,cron_id,source,started_at,finished_at,outcome,day,bound)
     VALUES('pruned',9,'legacy',100,110,'success',date('now'),1);
    INSERT INTO Envs(labels,createdAt,updatedAt) VALUES('invalid',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP),('["ok"]',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
    INSERT INTO Crontabs(id,command,schedule,isDisabled,status,createdAt,updatedAt)
     VALUES(9,'echo disabled','0 0 * * *',1,1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
    INSERT INTO RunningInstances(cron_id,pid,started_at,finished_at,status,exit_code,createdAt,updatedAt)
     VALUES (9,31,unixepoch()-8,unixepoch(),1,0,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP),
            (9,31,unixepoch()-8,unixepoch(),1,0,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP),
            (9,32,unixepoch()-6,unixepoch(),3,7,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP),
            (9,33,unixepoch()-3,unixepoch(),1,0,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP),
            (9,33,unixepoch()-4,unixepoch(),3,2,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
    INSERT INTO CrontabStats(ref_id,date,run_count,success_count,fail_count,total_time,max_time,createdAt,updatedAt)
      VALUES(9,date('now'),1,1,0,10,10,datetime('now','-1 minute'),datetime('now','-1 minute'));
  `);
  for (let i = 1; i <= prior; i++)
    db.prepare('INSERT INTO SchemaMigrations VALUES(?,CURRENT_TIMESTAMP)').run(
      'repair-legacy-daily-statistics-v' + i,
    );
  db.close();
  return { dir, storage };
}

async function boot({ dir, storage }, reject = false) {
  const env = {
    ...process.env,
    QL_DIR: dir,
    QL_DATA_DIR: dir,
    JWT_SECRET: randomBytes(40).toString('hex'),
    PATH: path.join(dir, 'bin') + ':' + process.env.PATH,
    QL_RUST_BIN: bin,
    QL_RUST_PANEL: '1',
    QL_RUST_STARTUP: '1',
    QL_RUST_SCHEDULER: 'native',
    QL_RUST_CRON_IDS: 'all',
    QL_RUST_DURABLE: '1',
    QL_RUST_BOOT_ID: 'volume',
    QL_RUST_START_AT: String(Date.now()),
    QL_RUST_CRON_HANDOFF: 'standalone',
    QL_SCHEDULER: 'node',
    BIND_HOST: '127.0.0.1',
    QlBaseUrl: '/',
    TZ: 'UTC',
  };
  const child = spawn(bin, ['--http', storage, '0'], {
    env,
    timeout: 15000,
    stdio: ['ignore', 'pipe', 'inherit'],
  });
  const exited = once(child, 'exit');
  try {
    const lines = createInterface({ input: child.stdout });
    const url = await Promise.race([
      once(lines, 'line').then(([line]) => 'http://' + line),
      exited.then(() => null),
    ]);
    if (reject) {
      assert.equal(url, null);
      assert.equal((await exited)[0], 1);
      return;
    }
    assert.ok(url);
    const token = path.join(dir, 'config/token.json');
    const original = JSON.parse(fs.readFileSync(token)).value;
    fs.unlinkSync(token);
    execFileSync(
      'bash',
      [
        '-ec',
        `
      source "$API"
      dir_db="$QL_DIR/db"
      file_auth_token="$QL_DIR/config/token.json"
      get_token
      [[ -n $__ql_token__ ]]
      echo '{"value":"stale","expiration":9999999999}' > "$file_auth_token"
      result=$(ql_api_request "$URL/open/crons")
      [[ $(jq -r .code <<< "$result") == 200 ]]
    `,
      ],
      {
        env: {
          ...env,
          API: path.resolve(__dirname, '../../../shell/api.sh'),
          URL: url,
        },
        timeout: 8000,
      },
    );
    assert.ok(JSON.parse(fs.readFileSync(token)).value === original);
    assert.notEqual(
      execFileSync(bin, ['--execution-uuid'], { encoding: 'utf8' }),
      execFileSync(bin, ['--execution-uuid'], { encoding: 'utf8' }),
    );
  } finally {
    if (child.exitCode === null && child.signalCode === null) child.kill();
    await exited;
    assert.ok(!fs.existsSync(path.join(dir, 'unexpected')));
  }
}

function snapshot(storage) {
  const db = new DatabaseSync(storage, { readOnly: true });
  const result = {};
  for (const query of [
    'SELECT id FROM SchemaMigrations ORDER BY id',
    'SELECT id,last_instance_id,last_execution_time,last_running_time,skip_if_pending FROM Crontabs',
    'SELECT id,state,instance_id,exit_code,counted FROM CronTriggers ORDER BY id',
    'SELECT ref_id,date,run_count,success_count,fail_count,untimed_count,total_time,max_time FROM CrontabStats ORDER BY ref_id,date',
    'SELECT * FROM CronBoundExitConflicts ORDER BY outcome',
    'SELECT * FROM CronUnmatchedBoundExits ORDER BY trigger_id',
    'SELECT * FROM CronStatRetention',
    'SELECT labels FROM Envs ORDER BY id',
  ])
    result[query] = db.prepare(query).all();
  assert.equal(
    db.prepare('PRAGMA integrity_check').get().integrity_check,
    'ok',
  );
  assert.deepEqual(db.prepare('PRAGMA foreign_key_check').all(), []);
  db.close();
  return result;
}

async function nodeMigrate(storage) {
  const db = new Sequelize({ dialect: 'sqlite', storage, logging: false });
  try {
    await migrateSchema(db);
  } finally {
    await db.close();
  }
}

for (const prior of [0, 1, 2, 3])
  test(
    'Node and Rust agree on volume after legacy repair v' + prior,
    async (t) => {
      const v = volume(t, prior);
      const copy = path.join(v.dir, 'expected.sqlite');
      fs.copyFileSync(v.storage, copy);
      await nodeMigrate(copy);
      const expected = snapshot(copy);
      for (let reopen = 0; reopen < 2; reopen++) {
        await boot(v);
        assert.deepEqual(snapshot(v.storage), expected);
      }
      await nodeMigrate(v.storage);
      assert.deepEqual(snapshot(v.storage), expected);
    },
  );

test('inconsistent Keyv snapshot rolls back schema changes and all receipts', async (t) => {
  const v = volume(t, 0);
  const cache = new DatabaseSync(path.join(v.dir, 'db/keyv.sqlite'));
  cache.exec(
    "UPDATE keyv SET value=json_set(value,'$.value.username','conflict')",
  );
  cache.close();
  await boot(v, true);
  const db = new DatabaseSync(v.storage, { readOnly: true });
  for (const table of ['SchemaMigrations', 'CronTriggers'])
    assert.equal(db.prepare('SELECT count(*) AS n FROM ' + table).get().n, 0);
  assert.ok(
    !db
      .prepare('PRAGMA table_info(Crontabs)')
      .all()
      .some((r) => r.name === 'last_instance_id'),
  );
  assert.equal(
    db.prepare('SELECT labels FROM Envs ORDER BY id LIMIT 1').get().labels,
    'invalid',
  );
  db.close();
});
