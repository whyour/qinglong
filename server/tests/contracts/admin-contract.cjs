// Give each scheduler exclusive ownership of the volume. The legacy reload
// shell is instrumented, so it cannot stop any unrelated service or delete data.
const test = require('node:test');
const assert = require('node:assert/strict');
const { once } = require('node:events');
const path = require('node:path');
const fs = require('node:fs');
const { DatabaseSync } = require('node:sqlite');
const { setTimeout: sleep } = require('node:timers/promises');
const reference = require('./reference-panel.cjs');

module.exports = async function admin(t, mark) {
  assert.equal(process.env.QL_OFFLINE_SYSTEM_TEST, '1');
  assert.ok(fs.existsSync('/.dockerenv'));
  const ctx = await require('./standalone-fixture.cjs')(t, {
    nativeOnly: true,
  });
  const { child, lines, dir, call, token } = ctx;
  const dbFile = path.join(dir, 'db/database.sqlite');
  const url = '/api/system/config/cron-concurrency';
  const put = (addr, url, body) => call(addr, url, 'PUT', body, token);
  const settings = async (addr) => {
    const db = new DatabaseSync(dbFile, { readOnly: true });
    const result = [];
    try {
      db.exec('PRAGMA busy_timeout=3000');
      for (const [value, expected] of [
        [2, 2],
        ['3', 3],
        [0, 0],
        [5, 5],
        [null, 0],
        [-1, 0],
        [1.5, 0],
        [2147483648, 0],
      ]) {
        const r = await put(addr, url, { cronConcurrency: value });
        const saved = JSON.parse(
          db.prepare("SELECT info FROM Auths WHERE type='systemConfig'").get()
            .info,
        );
        assert.equal(saved.cronConcurrency, expected);
        if ([1.5, -1, 2147483648].includes(value)) {
          assert.equal(r.status, 400);
          result.push([r.status, r.body.code]);
        } else {
          assert.equal(r.status, 200);
          assert.equal(r.body.code, 200);
          result.push(r);
        }
      }
      return result;
    } finally {
      db.close();
    }
  };
  const system = async (addr) => {
    const state = path.join(dir, '.tmp/panel-upgrade.json');
    const job = {
      id: 'same-job',
      action: 'apply',
      startedAt: Date.now(),
      pid: process.pid,
      status: 'running',
    };
    fs.writeFileSync(state, JSON.stringify(job));
    const result = await put(addr, '/api/update/system', { type: 'data' });
    assert.deepEqual(result, { status: 200, body: { code: 200, data: job } });
    fs.writeFileSync(state, JSON.stringify({ ...job, action: 'download' }));
    assert.equal((await put(addr, '/api/update/system', {})).body.code, 400);
    fs.unlinkSync(state);
    assert.equal((await put(addr, '/api/update/system', {})).body.code, 400);
  };
  let addr = ctx.rust;
  const values = await settings(addr);
  await system(addr);
  const headers = { authorization: 'Bearer ' + token };
  const live = path.join(dir, 'scripts', 'alias.sh');
  fs.writeFileSync(live, 'snapshot');
  const data = await fetch(addr + '/api/system/data/export', {
    method: 'PUT',
    body: JSON.stringify({ type: ['scripts'] }),
    headers: { ...headers, 'content-type': 'application/json' },
  });
  assert.equal(data.status, 200);
  const form = new FormData();
  form.append('data', await data.blob(), 'data.tgz');
  const upload = await fetch(addr + '/api/system/data/import', {
    method: 'PUT',
    headers,
    body: form,
  });
  assert.equal((await upload.json()).code, 200);
  fs.writeFileSync(live, 'after export');
  const replies = {};
  for (const target of ['reload', 'data']) {
    const line = once(lines, 'line', { signal: AbortSignal.timeout(30000) });
    const r = await put(addr, '/api/update/' + target, { type: 'system' });
    assert.deepEqual(r, { status: 200, body: { code: 200 } });
    replies[target] = r;
    addr = 'http://' + (await line)[0];
    let ready = false;
    for (let i = 0; i < 120; i++) {
      try {
        const response = await fetch(addr + '/api/health', {
          headers: { connection: 'close' },
          signal: AbortSignal.timeout(1500),
        });
        await response.text();
        if (response.status === 200) {
          ready = true;
          break;
        }
      } catch {}
      await sleep(100);
    }
    assert.ok(ready);
    assert.equal(
      (await call(addr, '/api/user', 'GET', undefined, token)).status,
      200,
    );
    assert.equal(
      fs.readFileSync(live, 'utf8'),
      target === 'reload' ? 'after export' : 'snapshot',
    );
  }
  const exited = once(child, 'exit');
  child.kill();
  await exited;
  const log = path.join(dir, 'reload-actions');
  fs.writeFileSync(
    path.join(dir, 'bin/ql'),
    '#!/bin/sh\nprintf "%s/%s\\n" "$1" "$2" >> "$QL_DIR/reload-actions"\n',
    { mode: 0o700 },
  );
  for (const target of ['reload', 'data']) {
    const ref = await reference(process.env.QL_PANEL_BASELINE_ROOT);
    try {
      addr = 'http://127.0.0.1:' + ref.port;
      await ref.language('en');
      if (target === 'reload') {
        await ref.scheduler('start');
        try {
          assert.deepEqual(await settings(addr), values);
        } finally {
          await ref.scheduler('stop');
        }
        mark('PUT ' + url, 'matched');
        await system(addr);
        mark('PUT /api/update/system', 'partial');
      }
      const route = '/api/update/' + target;
      const r = await put(addr, route, { type: 'system' });
      assert.deepEqual(r, replies[target]);
      const expected = 'reload/' + (target === 'data' ? 'data' : '') + '\n';
      for (let i = 0; i < 100; i++) {
        if (
          fs.existsSync(log) &&
          fs.readFileSync(log, 'utf8').endsWith(expected)
        )
          break;
        await sleep(30);
      }
      assert.ok(fs.readFileSync(log, 'utf8').endsWith(expected));
      mark('PUT ' + route, 'matched');
    } finally {
      await ref.stop();
    }
  }
};
if (require.main === module)
  test(
    'concurrency and legacy update targets',
    { timeout: 150000 },
    async (t) => {
      const seen = new Set();
      await module.exports(t, (k) => seen.add(k));
      assert.equal(seen.size, 4);
    },
  );
