// Run only inside startup-contract.sh's disposable, network-disabled containers.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { DatabaseSync } = require('node:sqlite');
const { setTimeout: sleep } = require('node:timers/promises');
const { createHash } = require('node:crypto');
const root = '/ql/data';
const database = root + '/db/database.sqlite';
const spool = root + '/spool/root';
const cmd = process.argv[2];
const external = '# unmanaged\n0 0 1 1 * true\n';
assert.equal(process.env.QL_STARTUP_FIXTURE, 'isolated');
assert.equal(fs.readFileSync(root + '/fixture', 'utf8'), 'test-only\n');

async function seed() {
  const base = require('node:module').createRequire('/work/base/package.json');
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
  await sequelize.sync();
  await base('./back/data/schemaMigrations').migrateSchema(sequelize);
  await SystemModel.create({
    type: 'systemConfig',
    info: { cronConcurrency: 1 },
  });
  const tasks = [];
  for (const [id, schedule] of [
    [200, '*/3 * * * * *'],
    [201, '* * * * *'],
    [202, '@boot'],
    [203, '@boot'],
    [204, '@once'],
  ]) {
    const model = await CrontabModel.create({
      id,
      name: 'fixture-' + id,
      command: id === 201 ? "task probe 'a#b%c'" : 'task probe',
      schedule,
      status: 1,
      isDisabled: id === 203 ? 1 : 0,
      allow_multiple_instances: 0,
      recovery_from: Date.now() - 60000,
    });
    tasks.push(model.get({ plain: true }));
  }
  const { SystemCronAdapter } = base('./back/cron/scheduling/systemCron');
  await new SystemCronAdapter(console).publish(tasks, () => 'system');
  const generated = fs.readFileSync(root + '/config/crontab.list', 'utf8');
  assert.ok(generated.includes('QL_SYSTEM_DISPATCHED='));
  assert.equal(fs.readFileSync(spool, 'utf8'), generated);
  fs.appendFileSync(spool, external);
  await sequelize.close();
  console.log('seeded develop system plan');
}

async function until(test, label) {
  const end = Date.now() + 130000;
  let reason;
  while (Date.now() < end) {
    try {
      const result = await test();
      if (result) return result;
    } catch (e) {
      reason = e.message;
    }
    await sleep(180);
  }
  throw Error(label + ' timed out ' + (reason || ''));
}
function children() {
  const found = {};
  for (const pid of fs.readdirSync('/proc').filter((s) => /^\d+$/.test(s))) {
    try {
      const env = fs
        .readFileSync('/proc/' + pid + '/environ', 'utf8')
        .split('\0');
      const exe = fs.readlinkSync('/proc/' + pid + '/exe');
      if (env.includes('SERVICE_TYPE=grpc') && exe.endsWith('/node'))
        found.grpc = Number(pid);
      if (
        exe.endsWith('/qinglong-server') ||
        exe.endsWith('/qinglong-runtime-shadow')
      )
        found.rust = Number(pid);
    } catch {}
  }
  return found;
}
// A cursor at shutdown is the first unadmitted slot, not a trigger.
function onlineSlots(windows, id, step, end) {
  const expected = [];
  for (const { first, stop } of windows) {
    for (let at = first[id]; at < (stop?.[id] ?? end); at += step) {
      expected.push(at);
    }
  }
  return expected;
}

async function legacy(db, rows, one) {
  const ready = async () => {
    const r = await fetch('http://127.0.0.1:5700/api/health', {
      signal: AbortSignal.timeout(3000),
    });
    const p = children();
    return (
      r.status === 200 &&
      p.grpc &&
      !p.rust &&
      !fs.existsSync(root + '/config/.rust-scheduler') &&
      p
    );
  };
  const current = await until(ready, 'legacy readiness');
  console.log('ready', cmd, current);
  const plan = fs.readFileSync(spool, 'utf8');
  assert.equal(plan, fs.readFileSync(root + '/config/crontab.list', 'utf8'));
  assert.equal(plan.split(external).length, 2);
  assert.equal(plan.includes('.pulse-'), false);
  assert.equal(plan.split('QL_SYSTEM_DISPATCHED=').length, 2);
  assert.ok(plan.includes('task restored'));
  assert.equal(
    one(
      "SELECT 1 FROM sqlite_master WHERE name IN ('RustCronFence','RustCronProduction','RustCronRollback')",
    ),
    undefined,
  );
  for (const t of ['RustCronTransfer', 'RustCronCursors'])
    assert.equal(one('SELECT count(*) AS n FROM ' + t).n, 0);
  assert.equal(one('SELECT isPinned FROM Crontabs WHERE id=200').isPinned, 1);
  const began = Date.now();
  await until(
    () =>
      rows().some(
        (r) =>
          r.cron_id === 200 &&
          r.owner !== 'rust-timer' &&
          r.started_at >= began &&
          r.counted === 1,
      ),
    'Node dispatch',
  );
  if (cmd === 'restart') {
    assert.equal(one('PRAGMA integrity_check').integrity_check, 'ok');
    console.log('normal Node restart OK');
    return;
  }
  await until(
    () =>
      rows().some(
        (r) =>
          r.cron_id === 201 &&
          r.owner !== 'rust-timer' &&
          r.source === 'system' &&
          r.counted === 1,
      ),
    'legacy BusyBox dispatch',
  );
  await until(
    () =>
      !one("SELECT 1 FROM CronTriggers WHERE state IN ('queued','running')") &&
      Date.now() % 3000 >= 500 &&
      Date.now() % 3000 < 2100 &&
      Date.now() % 60000 > 3000,
    'legacy settled',
  );
  const end = Date.now();
  const { since, windows } = JSON.parse(
    fs.readFileSync(root + '/native-cutoff', 'utf8'),
  );
  const all = rows();
  const starts = fs
    .readFileSync(root + '/events', 'utf8')
    .trim()
    .split('\n');
  assert.deepEqual(
    starts.sort(),
    all.map((r) => r.cron_id + ' ' + r.id).sort(),
  );
  assert.equal(new Set(starts).size, starts.length);
  assert.ok(all.every((r) => r.state === 'finished' && r.counted === 1));
  assert.equal(all.filter((r) => r.cron_id === 202).length, 3);
  const cron = all.filter((r) => r.cron_id === 200);
  const ids = new Set(cron.map((r) => r.id));
  const expected = onlineSlots(windows, 200, 3000, end + 1);
  assert.equal(cron.length, expected.length);
  for (const at of expected) {
    assert.ok(
      ids.has(
        createHash('sha256')
          .update(JSON.stringify(['200', 0, '*/3 * * * * *', at]))
          .digest('hex'),
      ),
      'missing slot ' + at,
    );
  }
  const system = all.filter((r) => r.cron_id === 201);
  assert.deepEqual(
    system
      .map(
        (r) =>
          r.scheduled_at ?? Math.floor(r.system_dispatch_at / 60000) * 60000,
      )
      .sort((a, b) => a - b),
    onlineSlots(windows, 201, 60000, end + 1),
  );
  assert.equal(
    one(
      "SELECT json_extract(info,'$.cronConcurrency') AS n FROM Auths WHERE type='systemConfig'",
    ).n,
    2,
  );
  const audit = all.map(
    ({
      id,
      cron_id,
      source,
      scheduled_at,
      system_dispatch_at,
      started_at,
      finished_at,
      counted,
      state,
    }) => ({
      id,
      cron_id,
      source,
      scheduled_at,
      system_dispatch_at,
      started_at,
      finished_at,
      counted,
      state,
    }),
  );
  fs.writeFileSync(
    root + '/audit.json',
    JSON.stringify({ since, end, windows, starts, records: audit }),
  );
  console.log(
    'RETURN_RESULT ' +
      JSON.stringify({
        since,
        end,
        launches: starts.length,
        system: system.length,
        boots: 3,
        duplicates: 0,
        missing: 0,
      }),
  );
}
async function probe() {
  const db = new DatabaseSync(database);
  db.exec('PRAGMA busy_timeout=1000');
  const one = (q, ...args) => db.prepare(q).get(...args);
  const rows = () =>
    db.prepare('SELECT * FROM CronTriggers ORDER BY scheduled_at').all();
  const ready = async () => {
    const r = await fetch('http://127.0.0.1:5700/api/health', {
      signal: AbortSignal.timeout(3000),
    });
    const p = children();
    return (
      r.status === 200 &&
      !p.grpc &&
      p.rust &&
      one('SELECT phase FROM RustCronTransfer WHERE id=1').phase === 'active' &&
      p
    );
  };
  const drained = () =>
    !one("SELECT 1 FROM CronTriggers WHERE state IN ('queued','running')") &&
    one('SELECT min(next_at) AS n FROM RustCronCursors').n > Date.now() + 700;
  if (cmd === 'interrupted') {
    assert.equal(one('SELECT phase FROM RustCronTransfer').phase, 'publishing');
    // Wait across a real deadline. There must be no early gRPC claims.
    await sleep(3300);
    assert.equal(
      one("SELECT 1 FROM CronTriggers WHERE owner='grpc'"),
      undefined,
    );
    assert.equal(
      one('SELECT pending FROM RustCronProduction').pending,
      fs.readFileSync(spool, 'utf8'),
    );
    assert.ok(one("SELECT 1 FROM sqlite_master WHERE name='RustCronFence'"));
    const attempt = one('SELECT boot FROM RustCronRollback WHERE id=1');
    assert.ok(
      one(
        "SELECT 1 FROM RustCronSpecial WHERE kind='boot' AND epoch=?",
        createHash('sha256').update(attempt.boot).digest('hex'),
      ),
    );
    console.log('rollback interrupted before acknowledgement');
    return;
  }
  if (cmd === 'legacy' || cmd === 'restart') return legacy(db, rows, one);
  const current = await until(ready, 'native readiness');
  assert.equal(current.grpc, undefined);
  assert.equal(fs.existsSync(root + '/config/grpc'), false);
  console.log('ready', cmd, current);
  const file = root + '/uptime.json';
  const windows =
    cmd === 'dual' ? [] : JSON.parse(fs.readFileSync(file, 'utf8'));
  const cursors = () =>
    Object.fromEntries(
      db
        .prepare(
          'SELECT cron_id,next_at FROM RustCronCursors WHERE cron_id IN (200,201)',
        )
        .all()
        .map((r) => [r.cron_id, r.next_at]),
    );
  const stopped = () => {
    windows.at(-1).stop = cursors();
    windows.at(-1).paused = Date.now();
    fs.writeFileSync(file, JSON.stringify(windows));
  };
  const resumed = () => {
    const previous = windows.at(-1);
    // A live tick may precede HTTP readiness.
    const first = cursors();
    for (const [id, step] of [
      [200, 3000],
      [201, 60000],
    ]) {
      const bound = previous?.stop[id] ?? 0;
      const row = one(
        'SELECT min(scheduled_at) AS at FROM CronTriggers WHERE cron_id=? AND scheduled_at>=?',
        id,
        bound,
      );
      first[id] = Math.min(first[id], row.at ?? Infinity);
      assert.equal(first[id] % step, 0);
      assert.ok(first[id] <= Date.now() + step);
      if (previous) {
        const minimum = previous.paused + (cmd === 'verify' ? 5000 : 0);
        assert.ok(first[id] > minimum, 'offline slot replayed for ' + id);
      }
    }
    windows.push({ first });
    fs.writeFileSync(file, JSON.stringify(windows));
  };
  if (cmd === 'dual') {
    resumed();
    const saved = fs.readFileSync(spool, 'utf8');
    assert.equal(saved.split(external).length, 2);
    const active = saved
      .split('\n')
      .filter((line) => line && !line.startsWith('#'));
    assert.deepEqual(active, [
      '0 0 1 1 * true',
      '* * * * * : > /ql/data/spool/.pulse-201',
    ]);
    const snapshot = one('SELECT * FROM RustCronProduction');
    assert.equal(snapshot.installed, saved);
    assert.ok(snapshot.original.includes('QL_SYSTEM_DISPATCHED='));
    assert.ok(
      fs
        .readFileSync(root + '/config/crontab.list', 'utf8')
        .includes('# retired by Rust:'),
    );
    // Simulate a cached wrapper which entered after installation.
    assert.equal(
      db
        .prepare(
          "INSERT INTO CronTriggers(id,cron_id,owner,source,state,observed_at,queued_at) VALUES('legacy-late',201,'crond:old','system','queued',1,1)",
        )
        .run().changes,
      0,
    );
    assert.equal((await fetch('http://127.0.0.1:5700/api/crons')).status, 401);
    const token = require('node:child_process')
      .execFileSync(process.execPath, ['/ql/static/build/token.js'], {
        encoding: 'utf8',
      })
      .trim()
      .split('\n')
      .pop();
    const headers = {
      authorization: 'Bearer ' + token,
      'content-type': 'application/json',
    };
    const get = await fetch('http://127.0.0.1:5700/open/crons/200', {
      headers,
    });
    assert.equal(get.status, 200);
    assert.equal((await get.json()).data.id, 200);
    const pin = await fetch('http://127.0.0.1:5700/open/crons/pin', {
      method: 'PUT',
      headers,
      body: '[200]',
    });
    assert.equal(pin.status, 200);
    assert.equal(one('SELECT isPinned FROM Crontabs WHERE id=200').isPinned, 1);
    const budget = await fetch(
      'http://127.0.0.1:5700/open/system/config/cron-concurrency',
      {
        method: 'PUT',
        headers,
        body: JSON.stringify({ cronConcurrency: 2 }),
      },
    );
    assert.equal(budget.status, 200);
    assert.equal(
      one(
        "SELECT json_extract(info,'$.cronConcurrency') AS n FROM Auths WHERE type='systemConfig'",
      ).n,
      2,
    );
    console.log('authorized Open API read and write OK');
    await until(
      () =>
        rows().some((r) => r.cron_id === 202 && r.counted) &&
        rows().some((r) => r.cron_id === 200 && r.counted) &&
        drained(),
      'first dispatch',
    );
    // The supervisor survives a Rust crash. Its receipt must settle this
    // exact trigger without executing the user's command a second time.
    fs.writeFileSync(root + '/hold', '');
    const readId = (name) => fs.readFileSync(root + '/' + name, 'utf8').trim();
    const running = await until(() => readId('inflight'), 'running task');
    assert.equal(
      one('SELECT state FROM CronTriggers WHERE id=?', running).state,
      'running',
    );
    process.kill(current.rust, 'SIGSTOP');
    const down = await fetch('http://127.0.0.1:5700/api/health', {
      signal: AbortSignal.timeout(5000),
    });
    assert.equal(down.status, 503);
    assert.equal((await down.json()).data.services.grpc, false);
    assert.equal(children().grpc, undefined);
    console.log('stopped Rust returns 503 without gRPC');
    stopped();
    process.kill(current.rust, 'SIGKILL');
    fs.unlinkSync(root + '/hold');
    const next = await until(async () => {
      const p = children();
      return !p.grpc && p.rust !== current.rust && (await ready());
    }, 'native restart');
    console.log('native restart', next);
    resumed();
    assert.equal(rows().filter((r) => r.cron_id === 202).length, 1);
    await until(drained, 'dual recovery');
    assert.equal(readId('completed'), running);
    const finished = one('SELECT * FROM CronTriggers WHERE id=?', running);
    assert.equal(finished.state, 'finished');
    assert.equal(finished.counted, 1);
    console.log('in-flight receipt settled once');
    return;
  }
  if (cmd === 'outage') {
    await until(drained, 'quiescence');
    process.kill(current.rust, 'SIGSTOP');
    stopped();
    // Reproduce the durable image after rename but before the last ACK.
    db.exec(
      'UPDATE RustCronProduction SET pending=installed,installed=original WHERE id=1',
    );
    db.exec(
      'PRAGMA cache_size=3; PRAGMA synchronous=EXTRA; BEGIN IMMEDIATE; UPDATE RustCronCursors SET next_at=next_at+86400000;CREATE TABLE TornWrite(x BLOB);INSERT INTO TornWrite VALUES(zeroblob(524288));',
    );
    assert.ok(fs.statSync(database + '-journal').size > 512);
    fs.writeFileSync(root + '/unclean', 'journal ready');
    await sleep(90000);
    throw Error('power interruption missing');
  }
  assert.equal(cmd, 'verify');
  resumed();
  assert.equal(windows.length, 3);
  assert.ok(windows[2].first[200] > windows[1].stop[200]);
  assert.equal(one('PRAGMA integrity_check').integrity_check, 'ok');
  assert.equal(
    one("SELECT 1 FROM sqlite_master WHERE name='TornWrite'"),
    undefined,
  );
  assert.equal(
    one("SELECT COUNT(*) AS n FROM RustCronSpecial WHERE kind='boot'").n,
    2,
  );
  await until(
    () =>
      rows().some(
        (r) => r.cron_id === 201 && r.source === 'system' && r.counted,
      ) &&
      rows().filter((r) => r.cron_id === 202 && r.counted).length === 2 &&
      drained(),
    'recovered slots and real crond',
  );
  process.kill(current.rust, 'SIGSTOP');
  const plan = one('SELECT installed, pending FROM RustCronProduction');
  assert.equal(plan.pending, null);
  assert.equal(plan.installed, fs.readFileSync(spool, 'utf8'));
  assert.equal(plan.installed.split(external).length, 2);
  assert.equal(
    fs.readFileSync(root + '/inflight', 'utf8'),
    fs.readFileSync(root + '/completed', 'utf8'),
  );
  const since = one('SELECT since FROM RustCronTransfer').since;
  const starts = fs
    .readFileSync(root + '/events', 'utf8')
    .trim()
    .split('\n');
  const all = rows();
  assert.ok(all.every((r) => r.state === 'finished' && r.counted === 1));
  assert.deepEqual(
    starts.sort(),
    all.map((r) => r.cron_id + ' ' + r.id).sort(),
  );
  assert.equal(new Set(starts).size, starts.length);
  assert.equal(all.filter((r) => r.cron_id === 202).length, 2);
  assert.equal(
    all.filter((r) => r.cron_id === 203 || r.cron_id === 204).length,
    0,
  );
  const counts = {};
  for (const [id, step, rule] of [
    [200, 3000, '*/3 * * * * *'],
    [201, 60000, '* * * * *'],
  ]) {
    const end = one(
      'SELECT next_at FROM RustCronCursors WHERE cron_id=?',
      id,
    ).next_at;
    assert.ok(end > Date.now() - 500 && end <= Date.now() + step);
    const expected = [];
    for (const at of onlineSlots(windows, id, step, end)) {
      expected.push(
        createHash('sha256')
          .update(JSON.stringify([String(id), 0, rule, at]))
          .digest('hex'),
      );
    }
    assert.deepEqual(
      all.filter((r) => r.cron_id === id).map((r) => r.id),
      expected,
    );
    counts[id] = expected.length;
  }
  for (const table of ['CronConcurrencyLeases', 'CronConcurrencyWaiters'])
    assert.equal(one('SELECT COUNT(*) AS n FROM ' + table).n, 0);
  fs.writeFileSync(
    root + '/native-cutoff',
    JSON.stringify({ since, windows, launches: starts.length }),
  );
  // Rebuild from the latest definitions, never restore the stale command.
  db.exec("UPDATE Crontabs SET command='task restored' WHERE id=201");
  console.log(
    'POWER_RESULT ' +
      JSON.stringify({
        since,
        counts,
        boots: 2,
        launches: starts.length,
        duplicates: 0,
        missing: 0,
        integrity: 'ok',
      }),
  );
}
(cmd === 'seed' ? seed() : probe()).then(
  () => process.exit(0),
  (e) => {
    console.error(e);
    process.exit(1);
  },
);
