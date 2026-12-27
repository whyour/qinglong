// Exercise exec, the timer and both SQLite files without a reference listener.
const assert = require('node:assert/strict');
const path = require('node:path');
const fs = require('node:fs');
const { once } = require('node:events');
const test = require('node:test');
const { setTimeout: sleep } = require('node:timers/promises');
test(
  'standalone restart and verified data reload on the same PID',
  { timeout: 120000 },
  async (t) => {
    assert.equal(process.env.QL_OFFLINE_SYSTEM_TEST, '1');
    assert.ok(fs.existsSync('/.dockerenv'));
    const ctx = await require('./standalone-fixture.cjs')(t, {
      nativeOnly: true,
    });
    const { dir, token, call, child, lines } = ctx;
    let round = 0;
    child.on('exit', (code, signal) =>
      console.log('standalone exit', code, signal),
    );
    let addr = ctx.rust;
    const api = (suffix, body) =>
      call(
        addr,
        '/api/system/' + suffix,
        body === undefined ? 'GET' : 'PUT',
        body,
        token,
      );
    const live = path.join(dir, 'scripts', 'example.sh');
    const staged = path.join(dir, '.tmp/data');
    const pending = path.join(dir, '.rust-restore-pending');
    const reload = async (body) => {
      console.log('reload request', ++round, body.type || 'plain');
      const ack = once(lines, 'line', { signal: AbortSignal.timeout(25000) });
      const pid = child.pid;
      const r = await api('reload', body);
      assert.equal(r.status, 200);
      assert.equal(r.body.code, 200);
      console.log('reload accepted', round);
      const [line] = await ack;
      assert.match(line, /^127\.0\.0\.1:\d+$/);
      addr = 'http://' + line;
      assert.equal(child.pid, pid);
      console.log('listener ready', round);
      // Binding happens before the scheduler is ready. Probe using short,
      // independent HTTP connections, never replay a modifying request.
      const deadline = Date.now() + 30000;
      let last;
      while (Date.now() < deadline) {
        try {
          const r = await fetch(addr + '/api/health', {
            headers: { connection: 'close' },
            signal: AbortSignal.timeout(1800),
          });
          await r.text();
          last = r.status;
          if (r.status === 200) break;
        } catch (e) {
          last = e.name;
        }
        await sleep(180);
      }
      assert.equal(
        last,
        200,
        'scheduler readiness after reload ' + round + ' (' + last + ')',
      );
      console.log('health ready', round);
      assert.equal(
        (
          await call(addr, '/api/user', 'GET', undefined, token, {
            connection: 'close',
          })
        ).status,
        200,
      );
      console.log('session ready', round);
    };
    assert.equal((await api('reload', { type: 'data' })).body.code, 400);
    fs.writeFileSync(live, 'initial');
    await reload({});
    assert.equal(fs.readFileSync(live, 'utf8'), 'initial');
    const headers = { authorization: 'Bearer ' + token };
    const response = await fetch(addr + '/api/system/data/export', {
      method: 'PUT',
      headers: { ...headers, 'content-type': 'application/json' },
      body: JSON.stringify({ type: ['scripts', 'config'] }),
    });
    assert.equal(response.status, 200);
    const bytes = await response.blob();
    const form = new FormData();
    form.append('data', bytes, 'data.tgz');
    const upload = await fetch(addr + '/api/system/data/import', {
      method: 'PUT',
      headers,
      body: form,
    });
    assert.equal((await upload.json()).code, 200);
    const keyv = path.join(staged, 'db/keyv.sqlite');
    const cache = fs.readFileSync(keyv);
    fs.writeFileSync(live, 'changed');
    fs.writeFileSync(keyv, 'corrupt');
    assert.equal((await api('reload', { type: 'data' })).body.code, 400);
    assert.equal(fs.readFileSync(live, 'utf8'), 'changed');
    assert.ok(!fs.existsSync(pending));
    fs.writeFileSync(keyv, cache);
    const previous = (await api('config')).body.data.info.panelTitle;
    assert.equal(
      (await api('config/panel-title', { panelTitle: 'updated' })).body.code,
      200,
    );
    assert.equal((await api('config')).body.data.info.panelTitle, 'updated');
    await reload({ type: 'data' });
    assert.equal(fs.readFileSync(live, 'utf8'), 'initial');
    assert.equal((await api('config')).body.data.info.panelTitle, previous);
    assert.ok(!fs.existsSync(pending));
    const dirs = fs
      .readdirSync(dir)
      .filter((n) => n.startsWith('.rust-previous-'));
    assert.equal(dirs.length, 1);
    assert.equal(
      fs.readFileSync(
        path.join(dir, dirs[0], 'previous/scripts/example.sh'),
        'utf8',
      ),
      'changed',
    );
    fs.writeFileSync(live, 'new');
    await reload({});
    assert.equal(fs.readFileSync(live, 'utf8'), 'new');
  },
);
