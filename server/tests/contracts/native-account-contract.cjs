const assert = require('node:assert/strict');
const { once } = require('node:events');
const { spawn } = require('node:child_process');
const path = require('node:path');
const readline = require('node:readline');

module.exports = async (
  t,
  { addresses, request, save, sign, now, nativeResponses, dir, binary },
) => {
  const { sequelize } = require('../../../back/data');
  const { SystemModel } = require('../../../back/data/system');
  const { shareStore } = require('../../../back/shared/store');
  const token = (device) => sign({ data: device, exp: now + 3600 });
  const desktop = token('desktop'),
    mobile = token('mobile');
  const headers = (jwt, device = 'desktop') => ({
    authorization: 'Bearer ' + jwt,
    'user-agent': device === 'mobile' ? 'iPhone' : 'X11',
  });
  const initial = {
    token: desktop,
    tokens: {
      desktop: [
        { value: desktop },
        { value: 'keep', extra: ':keep' },
        { value: desktop },
      ],
      mobile,
    },
    twoFactorActivated: true,
    twoFactorSecret: 'test-key',
    isTwoFactorChecking: true,
    twoFactorExpiresAt: now * 1000 + 300000,
    extra: {
      keep: [':base64:literal', '::', null],
      binary: Buffer.from('test'),
    },
  };
  // Match both the raw Keyv client and Sequelize's JSON representation of Buffer fields.
  async function snapshot() {
    const state = await shareStore.getAuthInfo();
    const row = await SystemModel.findOne({ where: { type: 'authConfig' } });
    const plain = JSON.parse(JSON.stringify(state));
    assert.deepEqual(plain, row.info);
    return plain;
  }
  async function reset() {
    await save(initial);
    await SystemModel.destroy({ where: { type: 'authConfig' } });
  }
  for (const [name, method] of [
    ['logout', 'POST'],
    ['two-factor/deactivate', 'PUT'],
  ]) {
    await t.test(
      'native ' +
        name +
        ' matches Node response, account stores and subsequent authorization',
      async () => {
        const route = '/api/user/' + name;
        const results = [];
        for (const port of [addresses.node, addresses.native]) {
          await reset();
          const denial = await request(port, route, method);
          assert.equal(denial.status, 401);
          const malformed = await request(
            port,
            route,
            method,
            { ...headers(desktop), 'content-type': 'application/json' },
            '{',
          );
          assert.equal(malformed.status, 400);
          assert.equal((await shareStore.getAuthInfo()).token, desktop);
          const response = await request(
            port,
            '/panel' + route + '/',
            method,
            headers(desktop),
          );
          assert.equal(response.status, 200);
          const state = await snapshot();
          if (name === 'logout') {
            assert.equal(typeof state.tokens.mobile[0].timestamp, 'number');
            state.tokens.mobile[0].timestamp = 0;
            assert.deepEqual(state.tokens.desktop, [
              { value: 'keep', extra: ':keep' },
            ]);
          }
          const check = async (jwt, device) =>
            (await request(port, '/api/user', 'GET', headers(jwt, device)))
              .status;
          assert.equal(await check(desktop), 401);
          assert.equal(
            await check(mobile, 'mobile'),
            name === 'logout' ? 200 : 401,
          );
          results.push({ denial, response, state });
        }
        assert.deepEqual(results[1], results[0]);
        nativeResponses.confirm(method + ' ' + route, results[1].response);
      },
    );
  }
  await t.test(
    'native credential rotation matches Node validation, response, password hash and session invalidation',
    async () => {
      const { verifyPassword } = require('../../../back/shared/password');
      const { gzipSync, deflateSync } = require('node:zlib');
      const route = '/api/user';
      const old = headers(desktop);
      const payload = { username: ':新用户', password: '滚动切换-🔑' };
      const send = (port, body, extra = {}) =>
        request(
          port,
          route,
          'PUT',
          { ...old, 'content-type': 'application/json', ...extra },
          body,
        );
      await reset();
      for (const input of [
        {},
        [],
        { username: '' },
        { username: 5 },
        { username: 'u', password: 'admin' },
        { ...payload, unknown: true },
        { ...payload, password: '𐀀'.repeat(513) },
      ]) {
        const body = JSON.stringify(input);
        const reference = await send(addresses.node, body);
        assert.ok(
          reference.status === 400 || JSON.parse(reference.body).code === 400,
        );
        const native = await send(addresses.native, body);
        assert.deepEqual(native, reference);
        nativeResponses.record('PUT ' + route, native);
        assert.equal((await shareStore.getAuthInfo()).token, desktop);
      }
      const result = [];
      for (const [port, body, extra] of [
        [addresses.node, JSON.stringify(payload), {}],
        [
          addresses.native,
          gzipSync(JSON.stringify(payload)),
          { 'content-encoding': 'gzip' },
        ],
        [
          addresses.native,
          deflateSync(new URLSearchParams(payload).toString()),
          {
            'content-type': 'application/x-www-form-urlencoded',
            'content-encoding': 'deflate',
          },
        ],
      ]) {
        await reset();
        const response = await send(port, body, extra);
        assert.equal(response.status, 200);
        assert.equal(JSON.parse(response.body).code, 200);
        const state = await snapshot();
        assert.equal(state.username, payload.username);
        assert.match(state.password, /^scrypt\$[0-9a-f]{32}\$[0-9a-f]{128}$/);
        assert.equal(
          await verifyPassword(payload.password, state.password),
          true,
        );
        assert.deepEqual(state.tokens, {});
        assert.equal(state.token, '');
        assert.equal(state.isTwoFactorChecking, false);
        assert.equal(state.twoFactorExpiresAt, 0);
        assert.equal(
          (
            await request(
              addresses.node,
              route,
              'GET',
              headers(mobile, 'mobile'),
            )
          ).status,
          401,
        );
        delete state.password;
        result.push({ response, state });
      }
      assert.deepEqual(result[1], result[0]);
      assert.deepEqual(result[2], result[0]);
      // The stored username/hash must also work through the reference login entry.
      const login = await request(
        addresses.node,
        route + '/login',
        'POST',
        { 'content-type': 'application/json' },
        JSON.stringify(payload),
      );
      assert.equal(JSON.parse(login.body).code, 420); // existing 2FA is preserved
      nativeResponses.confirm('PUT ' + route, result[1].response);
    },
  );
  await t.test(
    'native logout rolls back both account stores on failure, and concurrent revocations survive restart',
    async () => {
      const seed = {
        ...initial,
        tokens: { desktop: [{ value: desktop }], mobile: [{ value: mobile }] },
      };
      await save(seed);
      await SystemModel.destroy({ where: { type: 'authConfig' } });
      await SystemModel.create({
        type: 'authConfig',
        info: await shareStore.getAuthInfo(),
      });
      const before = await snapshot();
      await sequelize.query(
        "CREATE TRIGGER fixture_block_account BEFORE UPDATE ON Auths WHEN OLD.type='authConfig' BEGIN SELECT RAISE(ABORT,'fixture'); END",
      );
      const logout = (jwt, device) =>
        request(
          addresses.native,
          '/api/user/logout',
          'POST',
          headers(jwt, device),
        );
      try {
        assert.equal((await logout(desktop)).status, 500);
        assert.deepEqual(await snapshot(), before);
      } finally {
        await sequelize.query('DROP TRIGGER fixture_block_account');
      }
      const responses = await Promise.all([
        logout(desktop),
        logout(mobile, 'mobile'),
      ]);
      assert.deepEqual(
        responses.map((r) => r.status),
        [200, 200],
      );
      const after = await snapshot();
      assert.equal(after.token, '');
      assert.deepEqual(after.tokens, { desktop: [], mobile: [] });
      const child = spawn(
        binary,
        ['--http', path.join(dir, 'db/database.sqlite'), '0'],
        { stdio: ['ignore', 'pipe', 'inherit'] },
      );
      const exit = once(child, 'exit');
      try {
        const line = readline.createInterface({ input: child.stdout });
        const [address] = await Promise.race([
          once(line, 'line'),
          exit.then(() => {
            throw Error('native restart failed');
          }),
        ]);
        for (const [jwt, device] of [
          [desktop, 'desktop'],
          [mobile, 'mobile'],
        ]) {
          for (const port of [Number(address.split(':')[1]), addresses.node]) {
            assert.equal(
              (await request(port, '/api/user', 'GET', headers(jwt, device)))
                .status,
              401,
            );
          }
        }
      } finally {
        if (child.exitCode === null && !child.signalCode) child.kill('SIGTERM');
        await exit;
      }
    },
  );
};
