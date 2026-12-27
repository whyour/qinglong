const assert = require('node:assert/strict');
const { isDeepStrictEqual } = require('node:util');
const { setTimeout: delay } = require('node:timers/promises');
const { gzipSync } = require('node:zlib');
const { authenticator } = require('@otplib/preset-default');
const jwt = require('jsonwebtoken');
const { freshSlot } = require('./account-contract.cjs');

module.exports = async (
  t,
  {
    addresses: { native, node },
    request,
    save,
    user,
    nativeResponses,
    secret,
    setLang,
    reference,
  },
) => {
  const { shareStore, keyvStore } = require('../../../back/shared/store');
  const { SystemModel } = require('../../../back/data/system');
  const { sequelize } = require('../../../back/data');
  const { verifyPassword } = require('../../../back/shared/password');
  const login = '/api/user/login';
  const factor = '/api/user/two-factor/login';
  const logs = '/api/user/login-log';
  const notifications = '/api/system/notify-log';
  const creds = { username: user.username, password: user.password };
  const ip = '192.0.2.71';
  const send = (port, body = creds, source = ip, path = login, extra = {}) =>
    request(
      port,
      path,
      path === login ? 'POST' : 'PUT',
      {
        'content-type': 'application/json',
        'user-agent': 'X11',
        'x-forwarded-for': source,
        ...extra,
      },
      Buffer.isBuffer(body) ? body : JSON.stringify(body),
    );
  const state = async () => {
    const auth = await shareStore.getAuthInfo();
    // Inspect SQLite's actual JSON type. A model projection alone cannot
    // distinguish a raw JSON string from a double-encoded recovery record.
    const [rows] = await sequelize.query(
      "SELECT info, json_type(info) AS kind FROM Auths WHERE type='authConfig'",
    );
    assert.equal(rows.length, 1);
    assert.equal(rows[0].kind, 'object');
    assert.ok(
      isDeepStrictEqual(JSON.parse(rows[0].info), auth),
      'recovery copy disagrees with Keyv',
    );
    return auth;
  };
  const verify = async (res, days, mobile = false) => {
    assert.equal(res.status, 200);
    const body = JSON.parse(res.body);
    assert.equal(body.code, 200);
    const token = body.data.token;
    const decoded = jwt.verify(token, secret, { algorithms: ['HS384'] });
    assert.equal(decoded.exp - decoded.iat, 86400 * days);
    assert.match(decoded.data, /^[a-zA-Z0-9_-]{50,100}$/);
    const auth = await state();
    assert.equal(auth.token, token);
    assert.equal(auth.tokens[mobile ? 'mobile' : 'desktop'][0].value, token);
    assert.equal(auth.retries, 0);
    assert.ok(await verifyPassword(creds.password, auth.password));
    const headers = {
      authorization: 'Bearer ' + token,
      'user-agent': mobile ? 'iPhone' : 'X11',
    };
    for (const port of [node, native])
      assert.equal(
        (await request(port, '/api/user', 'GET', headers)).status,
        200,
      );
    return headers;
  };
  const channels = { where: { type: 'notification' } };
  await SystemModel.update({ info: {} }, channels);
  await setLang('zh');
  await reference.language('zh');

  await t.test(
    'native public login validates input, bearer, payload size, default credentials and blocked sources',
    async () => {
      await save({ username: 'admin', password: 'admin' });
      for (const [path, body, extra] of [
        [login, creds, {}],
        [login, {}, {}],
        [factor, { code: '123456' }, {}],
        [login, { ...creds, unknown: 'extra' }, {}],
        [login, creds, { authorization: 'Bearer invalid' }],
        [
          login,
          gzipSync(JSON.stringify({ ...creds, password: 'a'.repeat(17000) })),
          { 'content-encoding': 'gzip' },
        ],
      ]) {
        const original = await send(node, body, ip, path, extra);
        const rust = await send(native, body, ip, path, extra);
        assert.deepEqual(rust, original, path);
        assert.ok(
          original.status >= 400 || JSON.parse(original.body).code === 450,
        );
      }
      await save({ blockedIps: ['::ffff:' + ip] });
      const before = await shareStore.getAuthInfo();
      const denied = await send(native);
      assert.equal(JSON.parse(denied.body).code, 403);
      assert.deepEqual(denied, await send(node));
      assert.deepEqual(await shareStore.getAuthInfo(), before);
    },
  );

  await t.test(
    'login and OTP have independent request budgets, before business validation',
    async () => {
      const source = '192.0.2.85';
      for (const path of [factor, login]) {
        const limit = path === login ? 100 : 20;
        for (const port of [node, native]) {
          for (let i = 0; i < limit; i++) {
            assert.equal((await send(port, {}, source, path)).status, 400);
          }
          const res = await send(port, {}, source, path);
          assert.equal(res.status, 429);
          assert.equal((await send(port, {}, '192.0.2.86', path)).status, 400);
        }
      }
    },
  );
  await t.test(
    'native login upgrades plaintext, rotates sessions per device and returns the previous login metadata',
    async () => {
      const previous = {
        lastip: '::1',
        lastaddr: '本机地址',
        lastlogon: 12345,
        retries: 2,
        platform: 'desktop',
      };
      const initial = {
        ...previous,
        tokens: {
          desktop: 'legacy-device',
          mobile: Array.from({ length: 10 }, (_, i) => ({
            value: 'previous-' + i,
          })),
        },
      };
      const results = [];
      for (const port of [node, native]) {
        await save(initial);
        const res = await send(
          port,
          gzipSync(JSON.stringify(creds)),
          ip,
          login,
          { 'content-encoding': 'gzip', 'user-agent': 'iPhone' },
        );
        await verify(res, 20, true);
        const meta = JSON.parse(res.body).data;
        delete meta.token;
        assert.deepEqual(meta, previous);
        const auth = await state();
        assert.match(auth.password, /^scrypt\$/);
        assert.equal(auth.tokens.mobile.length, 10);
        assert.equal(auth.tokens.mobile[9].value, 'previous-8');
        assert.equal(auth.lastip, ip);
        assert.equal(auth.lastaddr, '内网IP');
        results.push({ meta, res });
      }
      assert.deepEqual(results[0].meta, results[1].meta);
      nativeResponses.confirm('POST ' + login, results[1].res);
      for (const source of ['2001:db8::1', '::1', '1.1.1.1']) {
        const addresses = [];
        for (const port of [node, native]) {
          await verify(await send(port, creds, source), 20);
          const auth = await state();
          addresses.push([auth.lastip, auth.lastaddr]);
        }
        assert.deepEqual(addresses[1], addresses[0]);
        assert.ok(addresses[1][1]);
      }
      await keyvStore.delete('authInfo');
      await verify(await send(native), 20);
    },
  );

  await t.test(
    'failure counters, localized messages, cooldown across password and OTP and isolation by IP',
    async () => {
      const bad = { ...creds, password: 'test-mismatch' };
      const source = '192.0.2.43';
      for (const lang of ['zh', 'en']) {
        await setLang(lang);
        await reference.language(lang);
        const responses = [];
        for (const port of [node, native]) {
          await save({});
          const rows = [];
          const from = lang === 'zh' ? source : '192.0.2.44';
          for (const code of [400, 400, 400, 410]) {
            const res = await send(port, bad, from);
            assert.equal(JSON.parse(res.body).code, code);
            rows.push(res);
          }
          const saved = await state();
          assert.equal(saved.retries, 3);
          for (const path of [login, factor]) {
            const res = await send(
              port,
              path === login ? creds : { ...creds, code: 'invalid' },
              from,
              path,
            );
            assert.equal(JSON.parse(res.body).code, 410);
            rows.push(res);
          }
          assert.deepEqual(await state(), saved);
          await verify(await send(port, creds, '192.0.2.45'), 20);
          responses.push(rows);
        }
        assert.deepEqual(responses[1], responses[0]);
      }
      await setLang('zh');
      await reference.language('zh');
    },
  );

  await t.test(
    'two-factor challenges work across both cutover directions and issue exactly one session',
    async () => {
      for (const [first, second] of [
        [node, native],
        [native, node],
      ]) {
        const seed = authenticator.generateSecret();
        await save({ twoFactorActivated: true, twoFactorSecret: seed });
        const start = Date.now();
        const challenge = await send(first);
        assert.deepEqual(JSON.parse(challenge.body), {
          code: 420,
          message: '',
        });
        const active = await state();
        assert.ok(active.isTwoFactorChecking);
        assert.ok(
          active.twoFactorExpiresAt >= start + 300000 &&
            active.twoFactorExpiresAt <= Date.now() + 300000,
        );
        const bad = await send(
          second,
          { ...creds, code: 'invalid' },
          ip,
          factor,
        );
        assert.equal(JSON.parse(bad.body).code, 430);
        assert.equal((await state()).retries, 1);
        await freshSlot();
        const code = authenticator.generate(seed);
        const finish = () => send(second, { ...creds, code }, ip, factor);
        const results = await Promise.all([finish(), finish()]);
        const status = (res) => JSON.parse(res.body).code;
        assert.deepEqual(results.map(status).sort(), [200, 450]);
        const res = results.find((r) => status(r) === 200);
        await verify(res, 60);
        const saved = await state();
        assert.equal(saved.isTwoFactorChecking, false);
        assert.equal(saved.twoFactorExpiresAt, 0);
        assert.equal(saved.tokens.desktop.length, 1);
        assert.equal(
          saved.lastTwoFactorStep,
          Math.floor(saved.lastlogon / 30000),
        );
        assert.equal(status(await send(first)), 420);
        assert.equal(status(await finish()), 430);
        if (second === native) nativeResponses.confirm('PUT ' + factor, res);
        await save({ ...active, twoFactorExpiresAt: Date.now() - 10 });
        assert.equal(status(await finish()), 450);
      }
    },
  );

  await t.test(
    'login audit failure rolls back both stores and allows retry, unknown channels prevent unsafe cutover',
    async () => {
      await save({});
      await verify(await send(native), 20);
      const before = await state();
      await sequelize.query(
        "CREATE TRIGGER reject_login BEFORE INSERT ON Auths WHEN NEW.type='loginLog' BEGIN SELECT RAISE(ABORT,'fixture'); END",
      );
      try {
        assert.equal((await send(native)).status, 500);
        assert.deepEqual(await state(), before);
      } finally {
        await sequelize.query('DROP TRIGGER reject_login');
      }
      await SystemModel.update(
        { info: { type: 'fixture-disabled' } },
        channels,
      );
      try {
        assert.equal((await send(native)).status, 503);
        assert.deepEqual(await state(), before);
      } finally {
        await SystemModel.update({ info: {} }, channels);
      }
      await verify(await send(native), 20);
    },
  );

  await t.test(
    'login and notification audit contents, read authorization, legacy ordering and retention',
    async () => {
      const clear = () =>
        SystemModel.destroy({ where: { type: ['loginLog', 'notifyLog'] } });
      const snapshots = [];
      for (const port of [node, native]) {
        await clear();
        await save({});
        await send(port, { ...creds, password: 'mismatch' });
        const auth = await verify(await send(port), 20);
        for (
          let i = 0;
          i < 100 &&
          (await SystemModel.count({ where: { type: 'notifyLog' } })) < 2;
          i++
        )
          await delay(20);
        const snapshot = [];
        for (const path of [logs, notifications]) {
          const res = await request(port, path, 'GET', auth);
          const rows = JSON.parse(res.body).data;
          assert.equal(rows.length, 2);
          for (const row of rows) {
            assert.ok(row.timestamp > 0);
            delete row.id;
            delete row.timestamp;
            if (row.content)
              row.content = row.content.replace(
                /\d{4}-\d\d-\d\d \d\d:\d\d:\d\d/,
                'TIME',
              );
          }
          if (path === logs)
            assert.deepEqual(
              rows.map((x) => x.status),
              [0, 1],
            );
          snapshot.push(rows);
        }
        snapshots.push(snapshot);
      }
      assert.deepEqual(snapshots[1], snapshots[0]);
      const auth = await verify(await send(native), 20);
      const seed = async () => {
        await clear();
        await SystemModel.bulkCreate(
          ['loginLog', 'notifyLog'].flatMap((type) =>
            Array.from({ length: type === 'loginLog' ? 103 : 203 }, (_, i) => ({
              type,
              info: { timestamp: Math.floor(i / 2), item: i },
            })),
          ),
        );
      };
      const results = [];
      for (const port of [node, native]) {
        await seed();
        const list = [];
        for (const [path, count] of [
          [logs, 103],
          [logs, 100],
          [notifications, 200],
        ]) {
          const res = await request(port, path, 'GET', auth);
          const rows = JSON.parse(res.body).data;
          assert.equal(rows.length, count);
          if (path === notifications)
            for (const row of rows) {
              assert.ok(row.id);
              delete row.id;
            }
          list.push(rows);
          if (port === native) nativeResponses.confirm('GET ' + path, res);
        }
        results.push(list);
      }
      assert.deepEqual(results[1], results[0]);
      await verify(await send(native), 20);
      for (const [type, count] of [
        ['loginLog', 100],
        ['notifyLog', 200],
      ])
        assert.equal(await SystemModel.count({ where: { type } }), count);
    },
  );
};
