// Compare a native panel and develop on an isolated database. The default
// gate's results and the cron suites are checked independently before joining.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const base = process.env.QL_PANEL_BASELINE_ROOT;
const file = process.env.QL_DEFAULT_REPORT;
const out = process.env.QL_STANDALONE_REPORT;
function read(p) {
  return JSON.parse(fs.readFileSync(p, 'utf8'));
}
test(
  'standalone panel route differential against develop',
  { timeout: 390000 },
  async (t) => {
    assert.ok(base && file && out && process.env.QL_SHADOW_BIN);
    const { summary, routes } = read(file);
    assert.equal(routes.length, 163);
    const missing = routes.filter((r) => !r.nativeBusinessSuccess);
    assert.equal(missing.length, 96);
    assert.equal(summary.nativeSuccess, 67);
    const key = (r) => r.method + ' ' + r.path;
    assert.equal(new Set(routes.map(key)).size, routes.length);
    const context = await require('./standalone-fixture.cjs')(t);
    const { dir, db, node, rust, call, token } = context;
    const seen = new Map();
    const mark = (k, what) => {
      assert.ok(
        missing.some((r) => key(r) === k),
        k,
      );
      assert.ok(!seen.has(k), k);
      seen.set(k, what);
    };
    const urlOf = (r) => r.path.replace(/:\w+/g, '1');
    await t.test(
      'compare every missing protected method with the actual develop denial',
      async () => {
        for (const r of missing) {
          if (!r.hybridDenialMatched) continue;
          const url = urlOf(r);
          const a = await call(node, url, r.method);
          const b = await call(rust, url, r.method);
          assert.equal(a.status, 401, key(r));
          assert.deepEqual(b, a, key(r));
          r.standaloneDenialMatched = true;
        }
      },
    );
    const records = new Set();
    for (const suite of ['views', 'events', 'plans', 'control']) {
      const prefix = path.join(
        path.dirname(file),
        suite + process.env.QL_TEST_MEMORY,
      );
      const log = fs.readFileSync(prefix + '.log', 'utf8');
      assert.match(log, /ℹ fail 0/);
      assert.match(log, /ℹ skipped 0/);
      for (const row of fs
        .readFileSync(prefix + '.routes', 'utf8')
        .trim()
        .split('\n'))
        records.add(row);
    }
    await t.test(
      'all opt-in cron routes returned a business success in a passing specialist suite',
      () => {
        const cron = missing.filter((r) => r.module === 'cron');
        assert.equal(cron.length, 29);
        for (const r of cron) {
          assert.ok(records.has(key(r)), key(r));
          mark(key(r), 'specialist');
        }
      },
    );
    for (const p of ['configs', 'scripts', 'logs'])
      await t.test('retired ' + p, async () => {
        let url = '/api/' + p + '/legacy';
        const a = await call(node, url, 'GET', undefined, token);
        const b = await call(rust, url, 'GET', undefined, token);
        assert.equal(a.body.code, 410);
        assert.deepEqual(b, a);
        mark('GET /api/' + p + '/:file', 'retired');
      });
    const compare = async (
      k,
      url,
      body,
      verify,
      normalize = (x) => x,
      kind = 'matched',
    ) => {
      await t.test(k, async () => {
        const method = k.split(' ')[0];
        const original = await call(node, url, method, body, token);
        assert.equal(original.status, 200, k + ' develop');
        assert.equal(original.body.code, 200, k + ' develop code');
        const actual = await call(rust, url, method, body, token);
        assert.equal(actual.status, 200, k + ' native');
        assert.equal(actual.body.code, 200, k + ' native code');
        assert.deepEqual(
          normalize(structuredClone(actual.body)),
          normalize(structuredClone(original.body)),
        );
        if (verify) await verify(actual.body.data);
        mark(k, kind);
      });
    };
    const get = async (s, url = s, ...args) =>
      compare('GET /api/' + s, '/api/' + url, undefined, ...args);
    await get('system', 'system', (x) => assert.ok(x.isInitialized));
    await get(
      'system/config',
      'system/config',
      (x) => assert.ok(x.effectiveCronConcurrency > 0),
      (v) => {
        assert.equal(v.data.availableCpus, 1);
        return v;
      },
    );
    await get('system/client-ip/config');
    await get('system/client-ip/diagnose');
    await get('dashboard/trend', 'dashboard/trend?days=3', (x) =>
      assert.equal(x.at(-1).total, 4),
    );
    for (const p of [
      'successes',
      'failures',
      'top-count',
      'top-time',
      'labels',
    ])
      await get('dashboard/' + p, 'dashboard/' + p, (x) => assert.ok(x.length));
    await require('./dashboard-contract.cjs')(t, context, mark);
    await get(
      'dependencies',
      'dependencies?type=nodejs&searchValue=local',
      (x) => assert.equal(x[0].id, 50),
    );
    await get('dependencies/:id', 'dependencies/50', (x) =>
      assert.equal(x.name, 'local-dep'),
    );
    await get('subscriptions', 'subscriptions?ids=%5B51%5D', (x) =>
      assert.equal(x[0].id, 51),
    );
    await get('subscriptions/:id', 'subscriptions/51', (x) =>
      assert.equal(x.name, 'local-sub'),
    );
    fs.mkdirSync(path.join(dir, 'log/sub'), { recursive: true });
    fs.writeFileSync(path.join(dir, 'log/sub/fixture.log'), 'abc123\n');
    db.exec("UPDATE Subscriptions SET log_path='sub/fixture.log' WHERE id=51");
    await get(
      'subscriptions/:id/log',
      'subscriptions/51/log?offset=2&limit=3',
      // Both readers enforce a four-byte minimum for UTF-8.
      (x) => assert.equal(x, 'c123'),
    );
    await get(
      'subscriptions/:id/logs',
      'subscriptions/51/logs',
      (x) => assert.equal(x[0].filename, 'fixture.log'),
      (v) => {
        for (const f of v.data) {
          assert.ok(f.time > 0);
          f.time = Math.floor(f.time);
        }
        return v;
      },
    );
    await t.test(
      'system log tail, pagination, no symlink traversal and in-place clear',
      async () => {
        const sys = path.join(dir, 'syslog');
        // The reference logger already wrote startup messages. Keep its
        // open files outside the directory being measured and cleared.
        fs.renameSync(sys, sys + '-reference');
        fs.mkdirSync(sys);
        const log = path.join(sys, 'sample.log');
        fs.writeFileSync(log, 'abcdef\n');
        const outside = path.join(dir, 'keep');
        fs.writeFileSync(outside, 'keep');
        const read = async (address) => {
          const res = await fetch(address + '/api/system/log?limit=4', {
            headers: { authorization: 'Bearer ' + token },
          });
          return [
            res.status,
            res.headers.get('x-ql-log-total'),
            res.headers.get('x-ql-log-truncated'),
            await res.text(),
          ];
        };
        const original = await read(node);
        assert.deepEqual(original, [200, '7', 'true', 'def\n']);
        assert.deepEqual(await read(rust), original);
        mark('GET /api/system/log', 'matched');
        const ino = fs.statSync(log).ino;
        const expected = await call(
          node,
          '/api/system/log',
          'DELETE',
          undefined,
          token,
        );
        assert.equal(expected.body.code, 200);
        assert.equal(fs.statSync(log).size, 0);
        fs.writeFileSync(log, 'new contents');
        fs.symlinkSync(outside, path.join(sys, 'other.log'));
        assert.deepEqual(await read(rust), [200, '12', 'true', 'ents']);
        assert.deepEqual(
          await call(rust, '/api/system/log', 'DELETE', undefined, token),
          expected,
        );
        assert.equal(fs.statSync(log).ino, ino);
        assert.equal(fs.statSync(log).size, 0);
        assert.equal(fs.readFileSync(outside, 'utf8'), 'keep');
        mark('DELETE /api/system/log', 'matched');
      },
    );
    const info = () =>
      JSON.parse(
        db.prepare("SELECT info FROM Auths WHERE type='systemConfig'").get()
          .info,
      );
    for (const [suffix, field, value] of [
      ['panel-title', 'panelTitle', 'standalone'],
      ['dependence-proxy', 'dependenceProxy', 'http://example.invalid'],
      ['lang', 'lang', 'zh'],
    ]) {
      const url = '/api/system/config/' + suffix;
      await t.test('PUT ' + url, async () => {
        const previous = info();
        const orig = await call(node, url, 'PUT', { [field]: value }, token);
        assert.equal(orig.body.code, 200);
        db.prepare("UPDATE Auths SET info=? WHERE type='systemConfig'").run(
          JSON.stringify(previous),
        );
        const side =
          suffix === 'lang'
            ? path.join(dir, 'shell/preload/lang_env.sh')
            : suffix === 'dependence-proxy'
            ? path.join(dir, 'config/dependence-proxy.sh')
            : null;
        const expected = side && fs.readFileSync(side, 'utf8');
        if (side) fs.unlinkSync(side);
        const direct = await call(rust, url, 'PUT', { [field]: value }, token);
        assert.deepEqual(direct, orig);
        assert.equal(info()[field], value);
        if (side) assert.equal(fs.readFileSync(side, 'utf8'), expected);
        mark('PUT ' + url, 'matched');
      });
    }
    await t.test('validate active client IP policy', async () => {
      const url = '/api/system/client-ip/config';
      const orig = await call(node, url, 'PUT', { trustProxy: '1' }, token);
      assert.equal(orig.body.code, 200);
      db.exec(
        "UPDATE Auths SET info=json_remove(info,'$.trustProxy') WHERE type='systemConfig'",
      );
      const res = await call(rust, url, 'PUT', { trustProxy: '1' }, token);
      assert.deepEqual(res, orig);
      assert.equal(info().trustProxy, '1');
      const diagnose = await call(
        rust,
        '/api/system/client-ip/diagnose',
        'GET',
        undefined,
        token,
        { 'x-forwarded-for': '192.0.2.1,192.0.2.2' },
      );
      assert.equal(diagnose.body.data.clientIp, '192.0.2.2');
      mark('PUT ' + url, 'matched');
    });
    await t.test('dependency cache cleanup and status', async () => {
      const url = '/api/system/config/dependence-clean';
      const seed = () => {
        fs.mkdirSync(path.join(dir, 'dep_cache/node'), { recursive: true });
        db.exec('UPDATE Dependences SET status=1 WHERE id=50');
      };
      seed();
      const expected = await call(node, url, 'PUT', { type: 'node' }, token);
      assert.equal(expected.body.code, 200);
      seed();
      assert.deepEqual(
        await call(rust, url, 'PUT', { type: 'node' }, token),
        expected,
      );
      assert.equal(fs.existsSync(path.join(dir, 'dep_cache/node')), false);
      assert.equal(
        db.prepare('SELECT status FROM Dependences WHERE id=50').get().status,
        2,
      );
      mark('PUT ' + url, 'matched');
    });
    for (const suffix of ['', '/force'])
      await t.test('delete cancelled dependency' + suffix, async () => {
        const url = '/api/dependencies' + suffix;
        const seed = () =>
          db.exec(
            "INSERT OR REPLACE INTO Dependences(id,name,type,log,status,createdAt,updatedAt) VALUES(52,'dep-test',0,'[]',7,'2026-01-01 00:00:00','2026-01-01 00:00:00')",
          );
        seed();
        const expected = await call(node, url, 'DELETE', [52], token);
        assert.equal(expected.body.code, 200);
        seed();
        assert.deepEqual(
          await call(rust, url, 'DELETE', [52], token),
          expected,
        );
        assert.ok(!db.prepare('SELECT id FROM Dependences WHERE id=52').get());
      });
    await t.test('subscription status callback', async () => {
      const url = '/api/subscriptions/status';
      const payload = { ids: [51], status: '0', pid: '23' };
      const orig = await call(node, url, 'PUT', payload, token);
      assert.equal(orig.body.code, 200);
      db.exec('UPDATE Subscriptions SET status=1,pid=null WHERE id=51');
      assert.deepEqual(await call(rust, url, 'PUT', payload, token), orig);
      assert.deepEqual(
        {
          ...db
            .prepare('SELECT status,pid FROM Subscriptions WHERE id=51')
            .get(),
        },
        { status: 0, pid: 23 },
      );
      mark('PUT ' + url, 'matched');
    });
    await t.test(
      'an unknown refresh job is never considered a successful refresh',
      async () => {
        const url =
          '/api/dependencies/refresh/12345678-1234-4123-8123-123456789abc';
        const a = await call(node, url, 'GET', undefined, token);
        assert.equal(a.status, 404);
        assert.deepEqual(await call(rust, url, 'GET', undefined, token), a);
      },
    );
    // Keep gaps explicit. New routes and broken successes cannot silently
    // turn into expected rejections. Never run a real update or fetch.
    await require('./subscription-contract.cjs')(t, context, mark);
    await require('./dependency-contract.cjs')(t, context, mark);
    await require('./system-contract.cjs')(t, context, mark);
    await context.close();
    await t.test(
      'standalone to develop concurrency and legacy reload aliases',
      async (st) => require('./admin-contract.cjs')(st, mark),
    );
    // A normal HTTP response only verifies admission. Require separate PID 1
    // evidence for activation, rollback, interrupted preparation and restart.
    if (process.env.QL_RELEASE_REPORT) {
      await t.test(
        'native activation evidence for this binary and memory limit',
        () => {
          const report = read(process.env.QL_RELEASE_REPORT);
          const digest = require('node:crypto')
            .createHash('sha256')
            .update(fs.readFileSync(process.env.QL_SHADOW_BIN))
            .digest('hex');
          assert.equal(
            report.bytes,
            Number(process.env.QL_TEST_MEMORY) * 1048576,
          );
          assert.equal(report.original, digest);
          assert.match(report.candidate, /^[a-f0-9]{64}$/);
          assert.notEqual(report.candidate, digest);
          assert.ok(report.settled >= 10);
          for (const field of ['rollback', 'interrupted', 'reopened'])
            assert.equal(report[field], true);
          assert.deepEqual(report.routes, {
            'PUT /api/system/reload': report.candidate,
            'PUT /api/update/system': report.original,
          });
          for (const route of Object.keys(report.routes)) {
            assert.equal(seen.get(route), 'partial');
            seen.set(route, 'release');
          }
        },
      );
    }
    assert.equal(seen.size, 96);
    const totals = {};
    for (const r of missing) {
      assert.ok(!r.hybridDenialMatched || r.standaloneDenialMatched, key(r));
      const state = seen.get(key(r));
      r.standalone = state;
      totals[state] = (totals[state] || 0) + 1;
    }
    fs.writeFileSync(out, JSON.stringify({ summary, totals, routes }, null, 2));
    console.log('standalone outcomes', totals);
    if (process.env.QL_REQUIRE_STANDALONE === '1') {
      const pending = missing.filter(
        (r) =>
          !['matched', 'specialist', 'release', 'retired'].includes(
            r.standalone,
          ),
      );
      assert.deepEqual(pending.map(key), [], 'standalone compatibility gaps');
    }
  },
);
