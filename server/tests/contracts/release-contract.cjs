// This driver runs inside the disposable PID 1 container, outside the panel.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { createHash, randomBytes } = require('node:crypto');
const { DatabaseSync } = require('node:sqlite');
const { setTimeout: sleep } = require('node:timers/promises');
const data = '/ql/data';
const url = 'http://127.0.0.1:5700/panel';
const slots = '/ql/.rust-releases';
const env = () =>
  Object.fromEntries(
    fs
      .readFileSync('/proc/1/environ', 'utf8')
      .split('\0')
      .filter((s) => s.includes('='))
      .map((s) => [s.slice(0, s.indexOf('=')), s.slice(s.indexOf('=') + 1)]),
  );
const read = (file) => JSON.parse(fs.readFileSync(file));
const save = (file, obj) => fs.writeFileSync(file, JSON.stringify(obj));
const hash = (file) =>
  createHash('sha256').update(fs.readFileSync(file)).digest('hex');
const bin = (id) => '/work/target/release/native-' + id;
const commit = (id) => id.repeat(40);
let token;
async function api(route, body, code = 200) {
  const r = await fetch(url + '/api/' + route, {
    method:
      body === undefined
        ? 'GET'
        : route === 'user/login' || route === 'crons'
        ? 'POST'
        : 'PUT',
    headers: {
      connection: 'close',
      ...(token ? { Authorization: 'Bearer ' + token } : {}),
      'content-type': 'application/json',
    },
    signal: AbortSignal.timeout(7500),
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const result = await r.json();
  assert.equal(r.status, 200, route);
  assert.equal(result.code, code, route + ' ' + result.code);
  return result.data;
}
async function until(fn, label) {
  let last;
  for (let i = 0; i < 160; i++) {
    try {
      const value = await fn();
      if (value) return value;
    } catch (e) {
      last = e;
    }
    await sleep(150);
  }
  throw last || Error('Timeout ' + label);
}
const health = async () => {
  const h = await api('health');
  assert.equal(h.status, 'ok');
  assert.equal(h.services.grpc, true);
  return h.build;
};
function stage(id, version, mode = 'ok') {
  const { QL_DIR: root, QL_BRANCH } = env();
  const branch = ['develop', 'debian-dev'].includes(QL_BRANCH)
    ? 'develop'
    : 'master';
  const tmp = path.join(root, '.tmp');
  const directory = 'upgrade-' + randomBytes(8).toString('hex');
  const dir = path.join(tmp, directory);
  const source = path.join(dir, 'qinglong-' + branch);
  const assets = path.join(dir, 'qinglong-static-' + branch);
  for (const sub of [source, assets + '/build', assets + '/dist'])
    fs.mkdirSync(sub, { recursive: true });
  for (const name of ['shell', 'cli', 'back/shared', 'sample'])
    fs.cpSync('/work/base/' + name, source + '/' + name, { recursive: true });
  for (const name of ['package.json', 'pnpm-lock.yaml'])
    fs.copyFileSync(root + '/' + name, source + '/' + name);
  fs.writeFileSync(source + '/version.yaml', 'version: ' + version + '\n');
  fs.writeFileSync(assets + '/dist/index.html', 'fixture ' + version);
  fs.writeFileSync(
    assets + '/build/app.js',
    "throw Error('Node must not start')\n",
  );
  const target = assets + '/build/qinglong-runtime-shadow';
  if (mode !== 'absent') fs.copyFileSync(bin(id), target);
  const files =
    require('/work/base/docker/build-manifest.cjs').collectBuildFiles(assets);
  const sourceCommit = commit(mode === 'mismatch' ? 'c' : id);
  save(assets + '/build-info.json', {
    version: 1,
    dirty: false,
    sourceCommit,
    lockfileSha256: hash(source + '/pnpm-lock.yaml'),
    files,
  });
  save(dir + '/ready.json', {
    root,
    source,
    static: assets,
    sourceCommit,
    dependenciesChanged: false,
  });
  save(tmp + '/upgrade-ready-' + branch + '.json', { directory });
  if (mode === 'interrupt') {
    // A real copy remains in flight long enough for the outer docker kill.
    const payload = source + '/fixture';
    fs.mkdirSync(payload);
    for (let i = 0; i < 16000; ++i) fs.writeFileSync(payload + '/' + i, 'x');
  }
  if (mode === 'escape') fs.symlinkSync('../../outside', source + '/outside');
  if (mode === 'damaged') fs.appendFileSync(target, 'bad');
  if (mode === 'ok')
    save(tmp + '/panel-upgrade.json', {
      status: 'ready',
      action: 'download',
      sourceCommit,
      version,
      stageDirectory: directory,
      backendSha256: files['build/app.js'],
    });
}
async function verify(id, version, previous) {
  const h = await health();
  assert.notEqual(h.instanceId, previous);
  assert.equal(h.version, version);
  assert.equal(h.sourceCommit, commit(id));
  assert.equal(h.backendSha256, hash(bin(id)));
  assert.equal(hash('/proc/1/exe'), h.backendSha256);
  assert.equal((await api('user')).username, 'isolated');
  assert.equal((await api('system/config')).info.panelTitle, 'persistent');
  assert.equal(
    await (await fetch(url + '/', { headers: { connection: 'close' } })).text(),
    'fixture ' + version,
  );
  assert.equal(fs.existsSync(data + '/unexpected'), false);
  for (const pid of fs
    .readdirSync('/proc')
    .filter((n) => /^\d+$/.test(n) && Number(n) !== process.pid)) {
    let exe;
    try {
      exe = fs.readlinkSync('/proc/' + pid + '/exe');
    } catch {
      continue;
    }
    assert.ok(!['node', 'pm2'].includes(path.basename(exe)), exe);
  }
  assert.equal(read(slots + '/active.json').sourceCommit, h.sourceCommit);
  return h;
}
async function outcome(job, status) {
  assert.equal(job.action, 'apply');
  assert.equal(job.status, 'running');
  assert.equal(job.pid, 1);
  const actual = await until(async () => {
    const st = await api('system/update-status');
    if (st.id === job.id && ['failed', 'completed'].includes(st.status))
      return st;
  }, 'apply result');
  assert.equal(actual.status, status, JSON.stringify(actual));
  console.log('apply', actual.version, actual.status, actual.error || '');
  return actual;
}
async function ticks(count) {
  const db = new DatabaseSync(data + '/db/database.sqlite', { readOnly: true });
  try {
    const rows = await until(() => {
      const list = db
        .prepare(
          'SELECT id,scheduled_at,state,counted FROM CronTriggers WHERE scheduled_at IS NOT NULL ORDER BY scheduled_at',
        )
        .all();
      if (
        list.length >= count &&
        list.every((r) => r.state === 'finished' && r.counted === 1)
      )
        return list;
    }, 'cron settlement');
    const actual = fs
      .readFileSync(data + '/starts', 'utf8')
      .trim()
      .split('\n');
    assert.deepEqual(
      actual,
      rows.map((r) => r.id),
    );
    assert.equal(new Set(actual).size, rows.length);
    for (let i = 1; i < rows.length; i++)
      assert.equal(rows[i].scheduled_at - rows[i - 1].scheduled_at, 3000);
    console.log('contiguous settled slots', rows.length);
    return rows.length;
  } finally {
    db.close();
  }
}
async function run() {
  assert.ok(fs.existsSync('/.dockerenv') && process.env.QL_RUST_PANEL === '1');
  const original = await until(health, 'initial health');
  if (process.argv[2] === 'crash') {
    const prev = read(data + '/release-test.json');
    token = prev.token;
    const h = await verify('a', '3.0.3', prev.instanceId);
    const job = await api('system/update-status');
    assert.equal(job.id, prev.pending);
    assert.equal(job.status, 'failed');
    assert.match(job.error, /interrupted/);
    const tmp = env().QL_DIR + '/.tmp';
    for (const file of [
      tmp + '/upgrade.lock',
      tmp + '/panel-job-launch/upgrade.lock',
      slots + '/' + prev.pending + '.partial',
    ]) {
      assert.equal(fs.existsSync(file), false, file);
    }
    // A fresh admission must be possible after PID 1 has been recycled.
    stage('b', '3.0.5', 'damaged');
    const retry = await api('update/system', {});
    assert.notEqual(retry.id, prev.pending);
    await outcome(retry, 'failed');
    const count = await ticks(prev.count + 2);
    save(data + '/release-test.json', {
      ...prev,
      count,
      instanceId: h.instanceId,
      interrupted: true,
    });
    console.log('interrupted preparation restored active release');
    return;
  }
  if (process.argv[2] === 'reopen') {
    const prev = read(data + '/release-test.json');
    token = prev.token;
    await verify('a', '3.0.3', prev.instanceId);
    assert.equal(prev.interrupted, true);
    const settled = await ticks(prev.count + 2);
    save(data + '/release-evidence.json', {
      bytes: Number(fs.readFileSync('/sys/fs/cgroup/memory.max', 'utf8')),
      original: hash(bin('a')),
      candidate: hash(bin('b')),
      settled,
      routes: prev.routes,
      rollback: true,
      interrupted: prev.interrupted,
      reopened: true,
    });
    console.log('cold re-entry OK');
    return;
  }
  assert.equal(original.sourceCommit, commit('a'));
  const auth = {
    username: 'isolated',
    password: randomBytes(24).toString('hex'),
  };
  await api('user/init', auth);
  token = (await api('user/login', auth)).token;
  await api('system/config/panel-title', { panelTitle: 'persistent' });
  await api('crons', {
    name: 'release-watch',
    schedule: '*/3 * * * * *',
    command: 'task fixture',
  });
  await ticks(2);
  stage('b', '3.0.0', 'absent');
  await api('update/system', {}, 400);
  stage('b', '3.0.0', 'damaged');
  await outcome(await api('system/reload', { type: 'system' }), 'failed');
  assert.equal((await health()).instanceId, original.instanceId);
  stage('b', '3.0.0', 'escape');
  await outcome(await api('update/system', {}), 'failed');
  stage('b', '3.0.1');
  const tmp = env().QL_DIR + '/.tmp';
  const live = tmp + '/upgrade.lock';
  fs.mkdirSync(live);
  fs.writeFileSync(live + '/pid', String(process.pid));
  await api('update/system', {}, 400);
  assert.equal(fs.readFileSync(live + '/pid', 'utf8'), String(process.pid));
  fs.unlinkSync(live + '/pid');
  fs.rmdirSync(live);
  const ready = read(tmp + '/panel-upgrade.json');
  save(tmp + '/panel-upgrade.json', { ...ready, sourceCommit: commit('c') });
  await api('update/system', {}, 400);
  save(tmp + '/panel-upgrade.json', ready);
  const first = await api('system/reload', { type: 'system' });
  await outcome(first, 'completed');
  const b = await verify('b', '3.0.1', original.instanceId);
  await ticks(3);
  stage('a', '3.0.2', 'mismatch');
  const error = await outcome(
    await api('update/system', { type: 'data' }),
    'failed',
  );
  assert.match(error.error, /identity/);
  const back = await verify('b', '3.0.1', b.instanceId);
  stage('a', '3.0.3');
  await outcome(await api('update/system', { type: 'data' }), 'completed');
  const a = await verify('a', '3.0.3', back.instanceId);
  const count = await ticks(5);
  stage('b', '3.0.4', 'interrupt');
  const safe = await ticks(count + 1);
  const pending = await api('update/system', {});
  assert.equal((await api('system/reload', { type: 'system' })).id, pending.id);
  await api('system/reload', {}, 400);
  const partial = slots + '/' + pending.id + '.partial';
  await until(() => fs.existsSync(partial), 'copy in progress');
  assert.ok(fs.existsSync(env().QL_DIR + '/.tmp/upgrade.lock'));
  save(data + '/release-test.json', {
    token,
    instanceId: a.instanceId,
    count: safe,
    pending: pending.id,
    routes: {
      'PUT /api/system/reload': b.backendSha256,
      'PUT /api/update/system': a.backendSha256,
    },
  });
  console.log('both release routes, bad hash, rollback, session, timer OK');
}
run().catch((e) => {
  console.error(e);
  process.exitCode = 1;
});
