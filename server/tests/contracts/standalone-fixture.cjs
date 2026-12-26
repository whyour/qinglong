const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const { randomBytes } = require('node:crypto');
const { DatabaseSync } = require('node:sqlite');

const { setTimeout: sleep } = require('node:timers/promises');
const { createInterface } = require('node:readline');
const base = process.env.QL_PANEL_BASELINE_ROOT;

module.exports = async function fixture(t, { nativeOnly = false } = {}) {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'panel-route-'));
  const dir = path.join(tmp, 'data');
  const env = {
    PATH: path.join(dir, 'bin') + path.delimiter + process.env.PATH,
    ...(process.env.QL_OFFLINE_SYSTEM_TEST === '1'
      ? { QL_CONTAINER: 'false' }
      : {}),
    QL_DIR: dir,
    QL_DATA_DIR: dir,
    JWT_SECRET: randomBytes(32).toString('hex'),
    NODE_ENV: 'production',
    BIND_HOST: '127.0.0.1',
    LANG: 'en_US.UTF-8',
    TZ: 'UTC',
    QlBaseUrl: '/',
  };
  Object.assign(process.env, env);
  for (const folder of [
    'bin',
    'ssh.d',
    'raw',
    'config/.rust-scheduler',
    'static/dist',
    'db',
    'shell/preload',
    'back/shared',
    '.tmp',
  ])
    fs.mkdirSync(path.join(dir, folder), { recursive: true });
  for (const f of [
    'shell/cron-command.py',
    'back/shared/managedExit.cjs',
    'version.yaml',
  ])
    fs.copyFileSync(path.join(base, f), path.join(dir, f));
  fs.symlinkSync(path.join(base, 'cli'), path.join(dir, 'cli'));
  fs.writeFileSync(path.join(dir, '.env'), '');
  fs.writeFileSync(path.join(dir, 'static/dist/index.html'), 'fixture');
  fs.cpSync(path.join(base, 'shell'), path.join(dir, 'shell'), {
    recursive: true,
  });
  fs.cpSync(path.join(base, 'sample'), path.join(dir, 'sample'), {
    recursive: true,
  });
  fs.writeFileSync(path.join(dir, 'config/config.sh'), '');
  // Use develop's real downloader for the loopback fixture. Other
  // operations are instrumented without contacting external services.
  fs.writeFileSync(
    path.join(dir, 'bin/ql'),
    [
      '#!/bin/bash',
      'if [[ "$1" == rmlog ]];then echo "$2" >> "$QL_DIR/cleanup-runs";exit 0;fi',
      'printf "%s\\n" "$SUB_ID" >> "$QL_DIR/started"',
      'printf "ARG=<%s>\\n" "$@"',
      'printf "fixture-stderr\\n" >&2',
      'case "$2" in',
      '  http://127.0.0.1:*/owner/payload.sh) exec bash "$QL_DIR/shell/update.sh" "$@" ;;',
      '  */slow.sh) exec sleep 60 ;;',
      '  *) exit 0 ;;',
      'esac',
      '',
    ].join('\n'),
    { mode: 0o700 },
  );
  const database = path.join(dir, 'db/database.sqlite');
  const child = spawn(process.env.QL_SHADOW_BIN, ['--http', database, '0'], {
    env: {
      ...process.env,
      QL_RUST_PANEL: '1',
      QL_RUST_STARTUP: '1',
      QL_RUST_SCHEDULER: 'native',
      QL_RUST_CRON_IDS: 'all',
      QL_RUST_DURABLE: '1',
      QL_RUST_CRON_HANDOFF: 'standalone',
      QL_SCHEDULER: 'node',
      QL_RUST_BOOT_ID: 'fixture',
      QL_RUST_START_AT: String(Date.now()),
    },
    stdio: ['ignore', 'pipe', 'inherit'],
  });
  let db, reference;
  const exited = once(child, 'exit');
  const close = async () => {
    db?.close();
    db = undefined;
    await reference?.stop();
    reference = undefined;
    if (child.exitCode === null && child.signalCode === null) child.kill();
    await exited;
  };
  t.after(async () => {
    await close();
    fs.rmSync(tmp, { recursive: true, force: true });
  });
  const lines = createInterface({ input: child.stdout });
  const [line] = await Promise.race([
    once(lines, 'line'),
    exited.then(() => {
      throw Error('standalone startup failed');
    }),
  ]);
  const rust = 'http://' + line;
  const call = async (addr, url, method = 'GET', body, token, extra = {}) => {
    const response = await fetch(addr + url, {
      method,
      headers: {
        ...extra,
        ...(token ? { authorization: 'Bearer ' + token } : {}),
        ...(body !== undefined ? { 'content-type': 'application/json' } : {}),
      },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(9000),
    });
    const text = await response.text();
    return { status: response.status, body: text ? JSON.parse(text) : null };
  };
  for (let i = 0; i < 60; i++) {
    if ((await call(rust, '/api/health')).status === 200) break;
    await sleep(100);
  }
  const account = {
    username: 'isolated',
    password: randomBytes(24).toString('hex'),
  };
  assert.equal(
    (await call(rust, '/api/user/init', 'PUT', account)).body.code,
    200,
  );
  const token = (await call(rust, '/api/user/login', 'POST', account)).body.data
    .token;
  if (nativeOnly) return { dir, rust, call, token, child, lines };
  db = new DatabaseSync(database);
  db.exec(`PRAGMA busy_timeout=3000;
 INSERT INTO Dependences(id,name,type,log,status,createdAt,updatedAt) VALUES (50,'local-dep',0,'[]',7,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
 INSERT INTO Subscriptions(id,name,url,alias,type,status,is_disabled,createdAt,updatedAt) VALUES (51,'local-sub','https://example.invalid','fixture','file',1,1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
 INSERT INTO Crontabs(id,name,command,schedule,isDisabled,status,labels,createdAt,updatedAt) VALUES(53,'test-task','task example','@once',0,1,'["sample","sample"]',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
 INSERT INTO CrontabStats(ref_id,date,run_count,success_count,fail_count,total_time,max_time,createdAt,updatedAt) VALUES(53,date('now'),4,3,1,18,8,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);`);
  reference = await require('./reference-panel.cjs')(base);
  await reference.language('en');
  const node = 'http://127.0.0.1:' + reference.port;
  return { dir, db, node, rust, call, token, close };
};
