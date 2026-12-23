const assert = require('node:assert/strict');
const { gzipSync } = require('node:zlib');
const { LoginThrottle } = require('../../../back/shared/loginThrottle');
const {
  PanelLoginThrottle,
} = require('../../../back/middlewares/rustPanelCredentials');
const { shareStore } = require('../../../back/shared/store');
const { SystemModel } = require('../../../back/data/system');
const { verifyPassword } = require('../../../back/shared/password');

module.exports = async (
  t,
  {
    addresses,
    request,
    save,
    sign,
    now,
    nativeResponses,
    socket,
    reference,
    setLang,
  },
) => {
  const bearer = sign({ data: 'policy-test', exp: now + 3600 });
  const auth = { authorization: 'Bearer ' + bearer };
  const json = { 'content-type': 'application/json' };
  const call = (port, path, method, body, headers = {}) =>
    request(port, path, method, { ...json, ...headers }, JSON.stringify(body));
  const remember = (method, path, res) =>
    nativeResponses.confirm(method + ' ' + path, res);
  const recovery = async () =>
    (await SystemModel.findOne({ where: { type: 'authConfig' } })).info;

  await t.test(
    'the Rust login throttle agrees with the develop policy across sources, expiry, clock changes and resets',
    async () => {
      const baseline = new LoginThrottle(),
        native = new PanelLoginThrottle();
      const start = 1700000000000,
        ip = '192.0.2.21',
        other = '2001:db8::7';
      await native.clear();
      const run = async (op, ...args) =>
        assert.equal(await native[op](...args), baseline[op](...args));
      for (let i = 0; i < 8; i++) {
        await run('fail', ip, start);
        for (const delta of [-1, 0, 999, 1000, 27000, 300000])
          await run('retryAfter', ip, start + delta);
        await run('retryAfter', other, start);
      }
      await run('fail', other, start);
      await run('retryAfter', ip, start + 899999);
      await run('retryAfter', ip, start + 900000);
      await run('fail', ip, start + 900000);
      await native.reset(other);
      baseline.reset(other);
      await run('fail', other, start + 901000);
      await native.clear();
      baseline.clear();
      await run('fail', ip, start);
      const tcp = await call(
        addresses.native,
        '/panel/v1/login/throttle',
        'POST',
        { op: 'clear' },
      );
      assert.equal(tcp.status, 404);
      await native.clear();
    },
  );

  await t.test(
    'unavailable throttle leaves an administrative credential reset uncommitted',
    async () => {
      const user = require('typedi').Container.get(
        require('../../../back/services/user').default,
      );
      await save({
        username: 'reset-fixture',
        password: 'old-fixture',
        tokens: { desktop: bearer },
      });
      const before = await shareStore.getAuthInfo();
      const env = 'QL_EXPERIMENTAL_RUST_HTTP_SOCKET';
      try {
        process.env[env] = socket + '.offline';
        await assert.rejects(
          user.resetAuthInfo({ password: 'new-test-credential' }),
          (err) => err.status === 503,
        );
      } finally {
        process.env[env] = socket;
      }
      assert.deepEqual(await shareStore.getAuthInfo(), before);
    },
  );

  await t.test(
    'native IP blacklist writes match the original HTTP response, Keyv and recovery copy',
    async () => {
      const path = '/api/user/ip-blacklist';
      const initial = {
        tokens: { desktop: bearer },
        marker: ':keep',
        blockedIps: [' ::FFFF:192.0.2.1 ', '[FE80::1%eth0]', '::1', '::1', ''],
      };
      for (const lang of ['zh', 'en']) {
        await setLang(lang);
        await reference.language(lang);
        for (const [method, ip] of [
          ['PUT', '::FFFF:192.0.2.1'],
          ['PUT', '::13'],
          ['PUT', '192.000.2.023'],
          ['DELETE', 'FE80::1'],
          ['DELETE', '::1'],
          ['DELETE', '192.0.2.99'],
        ]) {
          const results = [];
          for (const port of [addresses.node, addresses.native]) {
            await save(initial);
            const res = await call(port, path, method, { ip }, auth);
            assert.equal(res.status, 200);
            assert.equal(JSON.parse(res.body).code, 200);
            const state = await shareStore.getAuthInfo();
            assert.deepEqual(await recovery(), state);
            results.push({ res, state });
          }
          assert.deepEqual(results[1], results[0]);
          remember(method, path, results[1].res);
        }
      }
      await save(initial);
      for (const body of [
        {},
        { ip: 3 },
        { ip: '' },
        { ip: '::1%eth0' },
        { ip: '192.0.2.0/24' },
        { ip: '1.2.3.256', extra: true },
        { ip: '::1', extra: true },
      ]) {
        const a = await call(addresses.node, path, 'PUT', body, auth);
        assert.equal(a.status, 400);
        assert.deepEqual(
          await call(addresses.native, path, 'PUT', body, auth),
          a,
        );
      }
      await setLang('zh');
      await reference.language('zh');
    },
  );

  await t.test(
    'a blocklist written by Rust is enforced in both real password login paths',
    async () => {
      const source = '192.0.2.38',
        path = '/api/user/ip-blacklist';
      const creds = {
        username: 'policy-user',
        password: 'policy-test-password',
      };
      await save({ ...creds, tokens: { desktop: bearer }, blockedIps: [] });
      await call(addresses.native, path, 'PUT', { ip: source }, auth);
      for (const port of [addresses.node, addresses.experiment]) {
        const res = await call(port, '/api/user/login', 'POST', creds, {
          'x-forwarded-for': source,
        });
        assert.equal(JSON.parse(res.body).code, 403);
      }
      await call(addresses.native, path, 'DELETE', { ip: source }, auth);
      for (const port of [addresses.node, addresses.experiment]) {
        const res = await call(port, '/api/user/login', 'POST', creds, {
          'x-forwarded-for': source,
        });
        assert.equal(JSON.parse(res.body).code, 200);
      }
    },
  );

  await t.test(
    'both public login endpoints share the same source backoff in hybrid and develop',
    async () => {
      const creds = {
        username: 'factor-user',
        password: 'policy-test-password',
      };
      for (const port of [addresses.node, addresses.experiment]) {
        await save({
          ...creds,
          tokens: {},
          twoFactorSecret: 'JBSWY3DPEHPK3PXP',
          twoFactorActivated: true,
          isTwoFactorChecking: false,
        });
        const source = { 'x-forwarded-for': '192.0.2.41' };
        const query = async (path, method, data, headers) =>
          JSON.parse(
            (await call(port, '/api/user/' + path, method, data, headers)).body,
          );
        assert.equal((await query('login', 'POST', creds, source)).code, 420);
        for (let i = 0; i < 3; i++)
          assert.equal(
            (
              await query(
                'two-factor/login',
                'PUT',
                { ...creds, code: 'invalid' },
                source,
              )
            ).code,
            430,
          );
        assert.equal(
          (
            await query(
              'two-factor/login',
              'PUT',
              { ...creds, code: 'invalid' },
              source,
            )
          ).code,
          410,
        );
        const throttled = await query('login', 'POST', creds, source);
        assert.equal(throttled.code, 410);
        assert.ok(throttled.data > 0 && throttled.data <= 27);
        assert.equal(
          (
            await query('login', 'POST', creds, {
              'x-forwarded-for': '2001:db8::10',
            })
          ).code,
          420,
        );
      }
    },
  );

  await t.test(
    'native first setup honours the public request guard, parser limit, per-source budget and one-time write',
    async () => {
      const path = '/api/user/init';
      const seed = {
        username: 'admin',
        password: 'admin',
        marker: ':historic',
        token: bearer,
        tokens: { desktop: bearer },
      };
      const creds = {
        username: ':first-owner',
        password: 'setup-fixture-password',
      };
      const resultSets = [];
      for (const port of [addresses.node, addresses.native]) {
        await save(seed);
        const unsigned = { 'x-forwarded-for': '192.0.2.57' };
        const blocked = await call(port, path, 'PUT', creds, {
          ...unsigned,
          authorization: 'Bearer invalid',
        });
        assert.equal(blocked.status, 401);
        const huge = gzipSync(
          JSON.stringify({ ...creds, password: 'x'.repeat(17000) }),
        );
        assert.equal(
          (
            await request(
              port,
              path,
              'PUT',
              { ...json, 'content-encoding': 'gzip', ...unsigned },
              huge,
            )
          ).status,
          413,
        );
        for (let i = 0; i < 20; i++) {
          const invalid = await call(port, path, 'PUT', {}, unsigned);
          assert.equal(invalid.status, 400);
        }
        const limit = await call(port, path, 'PUT', creds, unsigned);
        assert.equal(limit.status, 429);
        const limited = await fetch('http://127.0.0.1:' + port + path, {
          method: 'PUT',
          headers: { ...json, ...unsigned },
          body: '{}',
        });
        assert.equal(limited.status, 429);
        assert.equal(limited.headers.get('x-ratelimit-limit'), '20');
        assert.equal(limited.headers.get('x-ratelimit-remaining'), '0');
        const retry = Number(limited.headers.get('retry-after'));
        assert.ok(retry > 0 && retry <= 900);
        const reset = Number(limited.headers.get('x-ratelimit-reset'));
        assert.ok(Math.abs(reset - Date.now() / 1000 - retry) < 3);
        await limited.text();
        const signed = { ...auth, 'x-forwarded-for': '192.0.2.58' };
        const admin = await call(
          port,
          path,
          'PUT',
          { username: 'first', password: 'admin' },
          signed,
        );
        assert.equal(JSON.parse(admin.body).code, 400);
        const race = await Promise.all(
          [1, 2].map(() => call(port, path, 'PUT', creds, signed)),
        );
        const codes = race.map((res) => JSON.parse(res.body).code).sort();
        // A request bearing a newly revoked legacy token may be denied before reaching the setup gate.
        assert.equal(codes[0], 200);
        assert.ok([401, 450].includes(codes[1]));
        const state = await shareStore.getAuthInfo();
        assert.equal(state.username, creds.username);
        assert.equal(state.marker, ':historic');
        assert.equal(state.token, '');
        assert.deepEqual(state.tokens, {});
        assert.deepEqual(state, await recovery());
        assert.ok(await verifyPassword(creds.password, state.password));
        const already = await call(port, path, 'PUT', {}, unsigned);
        assert.equal(JSON.parse(already.body).code, 450);
        const login = await call(
          addresses.node,
          '/api/user/login',
          'POST',
          creds,
          { 'x-forwarded-for': '192.0.2.59' },
        );
        assert.equal(JSON.parse(login.body).code, 200);
        resultSets.push({ admin, already, limit });
        if (port === addresses.native)
          remember(
            'PUT',
            path,
            race.find((res) => JSON.parse(res.body).code === 200),
          );
      }
      assert.deepEqual(resultSets[1], resultSets[0]);
    },
  );
};
