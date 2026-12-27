const assert = require('node:assert/strict');
const http = require('node:http');
const path = require('node:path');
const { execFileSync } = require('node:child_process');
const { once } = require('node:events');
const jwt = require('jsonwebtoken');
const { authenticator } = require('@otplib/preset-default');

module.exports = async function checkAccounts(t, ctx) {
  const { addresses, compare, request, save, user, secret, dir, socket } = ctx;
  const { SystemModel } = require('../../../back/data/system');
  const { shareStore } = require('../../../back/shared/store');
  const {
    issuePanelToken,
    verifyPanelTotp,
  } = require('../../../back/middlewares/rustPanelCredentials');
  const post = (port, route, method, body, token, mobile = false) =>
    request(
      port,
      '/api/user' + route,
      method,
      {
        'content-type': 'application/json',
        'user-agent': mobile ? 'iPhone' : 'X11',
        ...(token && { authorization: 'Bearer ' + token }),
      },
      body && JSON.stringify(body),
    );

  await t.test(
    'private issuer preserves Node JWT expiry units and both sides verify its tokens',
    async () => {
      const data = 'Aa8-'.repeat(15);
      for (const expiresIn of [
        '20d',
        '60d',
        '1.5 hours',
        '999',
        '-1s',
        '.5 WEEK',
      ]) {
        const token = await issuePanelToken(data, expiresIn);
        const claims = jwt.verify(token, secret, {
          algorithms: ['HS384'],
          ignoreExpiration: true,
        });
        const original = jwt.sign({ data, iat: claims.iat }, secret, {
          algorithm: 'HS384',
          expiresIn,
        });
        assert.deepEqual(claims, jwt.decode(original));
      }
      await assert.rejects(issuePanelToken(data, 'bad-duration'));
      for (const route of [
        '/panel/v1/session/issue',
        '/panel/v1/session/revoke',
        '/panel/v1/totp/check',
      ]) {
        assert.equal(
          (await request(addresses.native, route, 'POST')).status,
          404,
        );
      }
    },
  );

  await t.test(
    'Rust OTP matches the installed preset for historical key lengths, codes and time boundaries',
    async () => {
      const previous = authenticator.options;
      try {
        for (const epoch of [1700000009999, 1700000010000]) {
          authenticator.options = { epoch };
          for (const seed of [
            'MY',
            'MZXW6YTB'.repeat(128),
            'MZXW6YTBOI======',
            'JBSWY3DPEHPK3PXP',
            'GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ',
          ]) {
            const correct = authenticator.generate(seed);
            for (const code of [
              correct,
              'bad',
              correct + '0',
              String((Number(correct) + 1) % 1000000).padStart(6, '0'),
            ]) {
              assert.equal(
                await verifyPanelTotp(code, seed),
                authenticator.verify({ token: code, secret: seed }),
              );
            }
          }
        }
      } finally {
        authenticator.resetOptions();
        authenticator.options = previous;
      }
    },
  );

  await t.test(
    'notification settings match raw HTTP for current, legacy, empty and missing database rows',
    async () => {
      const where = { type: 'notification' };
      const token = jwt.sign({}, secret, {
        algorithm: 'HS384',
        expiresIn: '1h',
      });
      const headers = { authorization: 'Bearer ' + token };
      await save({ token });
      await SystemModel.destroy({ where });
      await compare('/api/user/notification', headers, 500);
      const row = await SystemModel.create({ ...where, info: null });
      for (const info of [
        null,
        false,
        0,
        1,
        1.25,
        '旧配置',
        {},
        { type: 'fixture', nested: { value: '青龙' } },
        ['old-value'],
      ]) {
        await row.update({ info });
        const result = await compare(
          '/panel/api/user/notification/',
          headers,
          200,
        );
        assert.deepEqual(result.data, info || {});
        await compare('/api/user/notification', headers, 200, 'HEAD');
      }
      // Older exports may have been serialized outside JavaScript. Exercise the
      // actual SQLite text, response bytes, cache validators and property order.
      const raw =
        '{"z":true,"12":"twelve","2":"two","01":"string","4294967295":"ordinary","a":[1.0,1e-6,1e-7,1e20,1e21,1000000000000000128,0.0000123456789012345,-0.0,1e400]}';
      await SystemModel.sequelize.query(
        'UPDATE Auths SET info=$raw WHERE id=$id',
        { bind: { raw, id: row.id } },
      );
      const full = await compare('/api/user/notification', headers, 200);
      assert.deepEqual(full.data, JSON.parse(JSON.stringify(JSON.parse(raw))));
      const normal = await request(
        addresses.node,
        '/api/user/notification',
        'GET',
        headers,
      );
      await compare(
        '/api/user/notification',
        { ...headers, 'if-none-match': normal.etag },
        304,
      );
      await row.update({ info: {} });
    },
  );

  await t.test(
    'native application listing matches Node field order, hides issued tokens and omits the system app',
    async () => {
      const { AppModel } = require('../../../back/data/open');
      const token = jwt.sign({}, secret, {
        algorithm: 'HS384',
        expiresIn: '1h',
      });
      const headers = { authorization: 'Bearer ' + token };
      await save({ token });
      await AppModel.destroy({ where: {} });
      const empty = await compare('/api/apps', headers, 200);
      assert.deepEqual(empty.data, []);
      await AppModel.bulkCreate([
        {
          name: 'system',
          client_id: 'fixture-system',
          client_secret: 'fixture-system-secret',
          scopes: ['system'],
          tokens: [],
        },
        {
          name: '对照',
          client_id: 'fixture-id',
          client_secret: 'fixture-client-secret',
          scopes: ['logs:read'],
          tokens: [{ value: 'fixture-app-token', expiration: 123 }],
        },
        {
          name: 'System',
          client_id: 'fixture-alt',
          client_secret: 'fixture-alt-secret',
          scopes: null,
          tokens: null,
        },
      ]);
      const list = await compare('/panel/api/apps/?ignored=1', headers, 200);
      assert.deepEqual(
        list.data.map((app) => app.name),
        ['对照', 'System'],
      );
      assert.ok(list.data.every((app) => app.tokens.length === 0));
      assert.equal(list.data[0].client_secret, 'fixture-client-secret');
      await compare('/api/apps', headers, 200, 'HEAD');
      await compare('/api/apps', {}, 401);
      await AppModel.destroy({ where: {} });
    },
  );
  await t.test(
    'rolling upgrades preserve account snapshots, device sessions, logout, password rotation and audit rows',
    async () => {
      const at = Math.floor(Date.now() / 1000);
      for (const [writer, other] of [
        [addresses.node, addresses.experiment],
        [addresses.experiment, addresses.node],
      ]) {
        const legacy = jwt.sign(
          { data: 'fixture-old-device', iat: at },
          secret,
          { algorithm: 'HS384', expiresIn: '1h' },
        );
        const creds = { username: user.username, password: user.password };
        await save({
          tokens: { mobile: legacy },
          token: '',
          fixtureExtension: { version: 1 },
          blockedIps: ['192.0.2.14'],
        });
        const before = await SystemModel.count({ where: { type: 'loginLog' } });
        async function persisted() {
          const cache = await shareStore.getAuthInfo();
          const snapshot = await SystemModel.findOne({
            where: { type: 'authConfig' },
          });
          assert.deepEqual(snapshot.info, cache);
          assert.deepEqual(cache.fixtureExtension, { version: 1 });
          assert.deepEqual(cache.blockedIps, ['192.0.2.14']);
          return cache;
        }
        const login = JSON.parse(
          (await post(writer, '/login', 'POST', creds)).body,
        );
        assert.equal(login.code, 200);
        const current = login.data.token;
        const claims = jwt.verify(current, secret, { algorithms: ['HS384'] });
        assert.match(claims.data, /^[a-zA-Z0-9_-]{50,100}$/);
        let state = await persisted();
        assert.equal(state.tokens.desktop[0].value, current);
        assert.equal(state.tokens.mobile[0].value, legacy);
        assert.match(state.password, /^scrypt\$/);
        assert.equal(
          await SystemModel.count({ where: { type: 'loginLog' } }),
          before + 1,
        );
        const mobile = {
          authorization: 'Bearer ' + legacy,
          'user-agent': 'iPhone',
        };
        await compare('/api/user', mobile, 200);
        const logout = await post(other, '/logout', 'POST', undefined, current);
        assert.deepEqual(JSON.parse(logout.body), { code: 200 });
        state = await persisted();
        assert.equal(state.token, '');
        assert.deepEqual(state.tokens.desktop, []);
        assert.equal(state.tokens.mobile[0].value, legacy);
        await compare('/api/user', { authorization: 'Bearer ' + current }, 401);
        await compare('/api/user', mobile, 200);
        // Read both SQLite stores from a fresh Node process after revocation.
        const base =
          process.env.QL_PANEL_BASELINE_ROOT ||
          path.resolve(__dirname, '../../..');
        const probe = `
        const {shareStore,keyvStore}=require('./back/shared/store');
        const {SystemModel}=require('./back/data/system');
        const {sequelize}=require('./back/data');
        (async()=>{try{
          const state=await shareStore.getAuthInfo();
          const db=await SystemModel.findOne({where:{type:'authConfig'}});
          require('node:assert/strict').deepEqual(state,db.info);
          if(state.token!=='' || state.tokens.desktop.length || state.tokens.mobile.length!==1)throw Error('Session state mismatch');
        }finally{await keyvStore.disconnect();await sequelize.close()}})().catch(()=>process.exitCode=1);
      `;
        execFileSync(
          process.execPath,
          ['-r', 'ts-node/register/transpile-only', '-e', probe],
          {
            cwd: base,
            env: {
              ...process.env,
              QL_DIR: dir,
              QL_DATA_DIR: dir,
              TS_NODE_PROJECT: path.join(base, 'back/tsconfig.json'),
            },
            stdio: 'pipe',
            timeout: 30000,
          },
        );
        const changed = await post(
          writer,
          '',
          'PUT',
          { username: user.username, password: 'rotated-fixture' },
          legacy,
          true,
        );
        assert.equal(JSON.parse(changed.body).code, 200);
        state = await persisted();
        assert.equal(state.token, '');
        assert.deepEqual(state.tokens, {});
        await compare('/api/user', mobile, 401);
      }
    },
  );

  await t.test(
    'Rust selects every duplicate logout entry, preserving other devices, extensions and oversized histories',
    async () => {
      const {
        selectPanelRevocations,
      } = require('../../../back/middlewares/rustPanelCredentials');
      const { default: UserService } = require('../../../back/services/user');
      const service = require('typedi').Container.get(UserService);
      for (const sessions of [
        ['other', 'match', 'match'],
        Array.from({ length: 300 }, (_, i) => (i % 2 ? 'other' : 'match')),
      ]) {
        const expected = sessions.flatMap((s, i) => (s === 'match' ? [i] : []));
        const decision = await selectPanelRevocations(
          'match',
          sessions,
          'match',
        );
        assert.equal(decision.clearLegacy, true);
        assert.deepEqual([...decision.remove], expected);
      }
      const other = {
        value: 'other',
        expiration: 2000000000,
        extension: { keep: true },
      };
      await save({
        token: 'match',
        tokens: {
          desktop: [{ value: 'match' }, other, { value: 'match' }],
          mobile: 'previous-mobile',
        },
      });
      await service.logout('desktop', 'match');
      const state = await shareStore.getAuthInfo();
      assert.deepEqual(state.tokens.desktop, [other]);
      assert.equal(state.token, '');
      assert.equal(state.tokens.mobile[0].value, 'previous-mobile');
      await service.logout('desktop', 'match');
      assert.deepEqual(await shareStore.getAuthInfo(), state);
    },
  );
  await t.test(
    'a mismatched signer cannot persist a session or successful login audit',
    async () => {
      const wrong = http.createServer(async (req, res) => {
        if (
          ['/panel/v1/password/check', '/panel/v1/totp/check'].includes(req.url)
        ) {
          req.resume();
          res.writeHead(204);
          return res.end();
        }
        const chunks = [];
        for await (const c of req) chunks.push(c);
        res.end(
          jwt.sign(JSON.parse(Buffer.concat(chunks)), 'fixture-wrong-secret', {
            algorithm: 'HS384',
          }),
        );
      });
      const endpoint = path.join(dir, 'wrong.sock');
      wrong.listen(endpoint);
      await once(wrong, 'listening');
      try {
        process.env.QL_EXPERIMENTAL_RUST_HTTP_SOCKET = endpoint;
        await save({ tokens: {} });
        const before = await shareStore.getAuthInfo();
        const count = await SystemModel.count({ where: { type: 'loginLog' } });
        const result = await post(addresses.experiment, '/login', 'POST', {
          username: user.username,
          password: user.password,
        });
        assert.equal(result.status, 503);
        assert.deepEqual(await shareStore.getAuthInfo(), before);
        assert.equal(
          await SystemModel.count({ where: { type: 'loginLog' } }),
          count,
        );
        const seed = authenticator.generateSecret();
        await save({
          tokens: {},
          twoFactorActivated: true,
          twoFactorSecret: seed,
          isTwoFactorChecking: true,
          twoFactorExpiresAt: Date.now() + 300000,
        });
        const challenge = await shareStore.getAuthInfo();
        const credentials = {
          username: user.username,
          password: user.password,
          code: authenticator.generate(seed),
        };
        const failedOtp = await post(
          addresses.experiment,
          '/two-factor/login',
          'PUT',
          credentials,
        );
        assert.equal(failedOtp.status, 503);
        assert.deepEqual(await shareStore.getAuthInfo(), challenge);
        assert.equal(
          await SystemModel.count({ where: { type: 'loginLog' } }),
          count,
        );
        process.env.QL_EXPERIMENTAL_RUST_HTTP_SOCKET = socket;
        await module.exports.freshSlot();
        const retry = await post(
          addresses.experiment,
          '/two-factor/login',
          'PUT',
          { ...credentials, code: authenticator.generate(seed) },
        );
        assert.equal(JSON.parse(retry.body).code, 200);
        const completed = await shareStore.getAuthInfo();
        assert.equal(completed.isTwoFactorChecking, false);
        assert.ok(Number.isInteger(completed.lastTwoFactorStep));
      } finally {
        process.env.QL_EXPERIMENTAL_RUST_HTTP_SOCKET = socket;
        await new Promise((resolve) => wrong.close(resolve));
      }
    },
  );
};

// A live six-digit code can expire while the password KDF runs. The tests above
// exercise both sides of the boundary separately with a fixed OTP epoch.
module.exports.freshSlot = async function freshSlot() {
  const remaining = 30000 - (Date.now() % 30000);
  if (remaining < 4000)
    await new Promise((resolve) => setTimeout(resolve, remaining + 25));
};
