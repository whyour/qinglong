const assert = require('node:assert/strict');
const { authenticator } = require('@otplib/preset-default');
const { freshSlot } = require('./account-contract.cjs');

module.exports = async (
  t,
  { addresses, request, save, sign, now, nativeResponses, user },
) => {
  const { shareStore } = require('../back/shared/store');
  const { SystemModel } = require('../back/data/system');
  const token = sign({ data: 'enrollment', exp: now + 3600 });
  const auth = { authorization: 'Bearer ' + token, 'user-agent': 'X11' };
  const enrollment = '/api/user/two-factor/init',
    activation = '/api/user/two-factor/active';
  const username = ':青龙 A/+!~';
  const post = (port, route, method, body, headers = auth) =>
    request(
      port,
      route,
      method,
      { ...headers, 'content-type': 'application/json' },
      JSON.stringify(body),
    );
  const state = async () => {
    const value = await shareStore.getAuthInfo();
    const row = await SystemModel.findOne({ where: { type: 'authConfig' } });
    assert.deepEqual(row.info, value);
    return value;
  };
  await t.test(
    'Node and Rust can enroll and activate each other’s authenticator and preserve the existing login flow',
    async () => {
      for (const [enroller, activator] of [
        [addresses.native, addresses.node],
        [addresses.node, addresses.native],
      ]) {
        await save({
          username,
          token,
          tokens: { desktop: [{ value: token }] },
          twoFactorActivated: false,
          twoFactorSecret: '',
        });
        const res = await request(
          enroller,
          '/panel' + enrollment + '/',
          'GET',
          auth,
        );
        const { data } = JSON.parse(res.body);
        assert.equal(res.status, 200);
        assert.match(data.secret, /^[A-Z2-7]{16}$/);
        assert.equal(
          data.url,
          authenticator.keyuri(username, 'qinglong', data.secret),
        );
        assert.equal((await state()).twoFactorSecret, data.secret);
        for (const body of [{}, { code: 3 }, { code: '', unknown: true }]) {
          assert.deepEqual(
            await post(addresses.native, activation, 'PUT', body),
            await post(addresses.node, activation, 'PUT', body),
          );
        }
        const before = await state();
        const wrong = 'invalid';
        const bad = await post(activator, activation, 'PUT', { code: wrong });
        assert.deepEqual(JSON.parse(bad.body), { code: 200, data: false });
        assert.deepEqual(await state(), before);
        await freshSlot();
        const correct = authenticator.generate(data.secret);
        const success = await post(
          activator,
          '/panel' + activation + '/',
          'PUT',
          { code: correct },
        );
        assert.deepEqual(JSON.parse(success.body), { code: 200, data: true });
        const active = await state();
        assert.equal(active.twoFactorActivated, true);
        assert.equal(active.twoFactorSecret, data.secret);
        assert.deepEqual(active.tokens, {});
        for (const port of [addresses.node, addresses.native]) {
          assert.equal(
            (await request(port, '/api/user', 'GET', auth)).status,
            401,
          );
        }
        const creds = { username, password: user.password };
        assert.equal(
          JSON.parse(
            (await post(addresses.node, '/api/user/login', 'POST', creds, {}))
              .body,
          ).code,
          420,
        );
        await freshSlot();
        const verified = await post(
          addresses.node,
          '/api/user/two-factor/login',
          'PUT',
          { ...creds, code: authenticator.generate(data.secret) },
          { 'user-agent': 'X11' },
        );
        const login = JSON.parse(verified.body);
        assert.equal(login.code, 200);
        const signed = {
          authorization: 'Bearer ' + login.data.token,
          'user-agent': 'X11',
        };
        assert.equal(
          (await request(addresses.native, '/api/user', 'GET', signed)).status,
          200,
        );
        assert.deepEqual(
          await request(addresses.native, enrollment, 'GET', signed),
          await request(addresses.node, enrollment, 'GET', signed),
        );
        assert.equal((await state()).twoFactorSecret, data.secret);
        if (enroller === addresses.native)
          nativeResponses.set('GET ' + enrollment, new Set([res.status]));
        if (activator === addresses.native)
          nativeResponses.set('PUT ' + activation, new Set([success.status]));
      }
    },
  );
  await t.test(
    'enrollment preserves active factors in legacy account records and HEAD rotates an inactive pairing secret',
    async () => {
      for (const active of [true, 1, 'yes', [], {}]) {
        await save({
          token,
          tokens: { desktop: token },
          twoFactorActivated: active,
          twoFactorSecret: 'JBSWY3DPEHPK3PXP',
        });
        const before = await shareStore.getAuthInfo();
        const expected = await request(addresses.node, enrollment, 'GET', auth);
        assert.equal(expected.status, 500);
        assert.deepEqual(
          await request(addresses.native, enrollment, 'GET', auth),
          expected,
        );
        assert.deepEqual(await shareStore.getAuthInfo(), before);
      }
      for (const port of [addresses.node, addresses.native]) {
        await save({
          token,
          tokens: { desktop: token },
          twoFactorActivated: false,
          twoFactorSecret: 'previous',
        });
        const res = await request(port, enrollment, 'HEAD', auth);
        assert.equal(res.status, 200);
        assert.equal(res.body, '');
        assert.match((await state()).twoFactorSecret, /^[A-Z2-7]{16}$/);
      }
    },
  );
  await t.test(
    'existing padded, lowercase, short and long authenticator seeds activate through native HTTP',
    async () => {
      for (const seed of [
        'MY',
        'mzxw6ytboi======',
        'JBSWY3DPEHPK3PXP',
        'MZXW6YTB'.repeat(32),
      ]) {
        await save({
          token,
          tokens: { desktop: token },
          twoFactorActivated: false,
          twoFactorSecret: seed,
        });
        await freshSlot();
        const response = await post(addresses.native, activation, 'PUT', {
          code: authenticator.generate(seed),
        });
        assert.deepEqual(JSON.parse(response.body), { code: 200, data: true });
        assert.equal((await state()).twoFactorSecret, seed);
      }
    },
  );
};
