const assert = require('node:assert/strict');
const { setTimeout: delay } = require('node:timers/promises');
const { randomBytes } = require('node:crypto');
const { gzipSync } = require('node:zlib');

module.exports = async (
  t,
  {
    addresses: { node, native },
    save,
    user,
    token,
    auth,
    request,
    nativeResponses,
    reference,
    setLang,
  },
) => {
  const { SystemModel } = require('../../../back/data/system');
  const { sequelize } = require('../../../back/data');
  const { shareStore } = require('../../../back/shared/store');
  const configure = '/api/user/notification';
  const notify = '/api/system/notify';
  const login = '/api/user/login';
  const creds = { username: user.username, password: user.password };
  const body = { title: '青龙 & test', content: 'line 1\nline 2 + 100%' };
  const where = { where: { type: 'notification' } };
  const put = (port, path, payload, headers = auth) =>
    request(
      port,
      path,
      'PUT',
      { 'content-type': 'application/json', ...headers },
      Buffer.isBuffer(payload) ? payload : JSON.stringify(payload),
    );
  const call = (port, data) =>
    request(
      port,
      login,
      'POST',
      { 'content-type': 'application/json', 'x-forwarded-for': '192.0.2.119' },
      JSON.stringify(data),
    );
  const fixture = await require('./notification-fixture.cjs')(t);
  const { cases, received, origin } = fixture;
  const webhook = (path) => ({
    type: 'webhook',
    webhookMethod: 'POST',
    webhookUrl: origin + path,
    webhookContentType: 'application/json',
    webhookBody: 'title:$title\nmessage:$content',
  });
  const change = (info) => SystemModel.update({ info }, where);
  const settings = async () => (await SystemModel.findOne(where)).info;
  const last = async () => {
    const [rows] = await sequelize.query(
      "SELECT id,info FROM Auths WHERE type='notifyLog' ORDER BY id DESC LIMIT 1",
    );
    if (!rows.length) return { id: 0 };
    const info = JSON.parse(rows[0].info);
    assert.ok(info.timestamp > 0);
    delete info.timestamp;
    return { id: rows[0].id, info };
  };
  const waitLog = async (id) => {
    for (let i = 0; i < 150; i++) {
      const row = await last();
      if (row.id > id) return row.info;
      await delay(20);
    }
    assert.fail('missing delivery audit');
  };
  await save({ token });
  await change({});
  try {
    await t.test(
      'native settings probe persists only on success and returns a fresh code',
      async () => {
        const config = webhook('/save');
        const results = [];
        for (const port of [node, native]) {
          await change({});
          const start = (await last()).id;
          const res = await put(port, configure, config);
          assert.equal(res.status, 200);
          const parsed = JSON.parse(res.body);
          assert.equal(parsed.code, 200);
          assert.match(parsed.data.code, /^\d{6}$/);
          delete parsed.data.code;
          const saved = await settings();
          assert.deepEqual(saved, config);
          const log = await waitLog(start);
          assert.equal(log.status, 0);
          assert.equal(log.notifyType, 'webhook');
          const read = await request(port, configure, 'GET', auth);
          assert.deepEqual(JSON.parse(read.body).data, config);
          results.push({ parsed, log, read });
          if (port === native) nativeResponses.confirm('PUT ' + configure, res);
        }
        assert.deepEqual(results[1], results[0]);
        for (const bad of [
          webhook('/reject'),
          { type: 'unknown' },
          webhook('/closed'),
        ]) {
          const results = [];
          for (const port of [node, native]) {
            const start = (await last()).id;
            const res = await put(port, configure, bad);
            assert.ok(res.status >= 400 || JSON.parse(res.body).code === 400);
            assert.deepEqual(await settings(), config);
            const log = await waitLog(start);
            assert.equal(log.status, 1);
            results.push({ res, log });
          }
          assert.deepEqual(results[1], results[0]);
        }
        for (const port of [node, native]) {
          const start = (await last()).id;
          const res = await put(port, configure, {});
          assert.equal(JSON.parse(res.body).code, 200);
          assert.deepEqual(await settings(), {});
          assert.equal((await last()).id, start);
        }
      },
    );
    await t.test(
      'first notification save recreates a missing row and preserves the original response shape',
      async () => {
        const results = [];
        for (const port of [node, native]) {
          await SystemModel.destroy(where);
          const res = await put(port, configure, {});
          assert.equal(res.status, 200);
          const result = JSON.parse(res.body);
          assert.equal(result.code, 200);
          assert.match(result.data.code, /^\d{6}$/);
          delete result.data.code;
          const row = await SystemModel.findOne(where);
          assert.deepEqual(row.info, {});
          for (const values of [
            result.data.dataValues,
            result.data._previousDataValues,
          ]) {
            assert.equal(values.id, row.id);
            assert.equal(values.updatedAt, row.updatedAt.toISOString());
            assert.equal(values.createdAt, row.createdAt.toISOString());
            delete values.id;
            delete values.updatedAt;
            delete values.createdAt;
          }
          results.push(result);
        }
        assert.deepEqual(results[1], results[0]);
      },
    );
    await t.test(
      'channel requests and audits match develop using only local recipients',
      async (t) => {
        const modes = new Set();
        for (const config of cases) {
          await t.test('notification ' + config.type, async () => {
            await change(config);
            const result = [];
            for (const port of [node, native]) {
              const start = (await last()).id;
              received.length = 0;
              const res = await put(
                port,
                notify,
                config.type === 'email'
                  ? { title: 'Test', content: 'one\ntwo' }
                  : body,
              );
              assert.equal(res.status, 200);
              assert.equal(
                JSON.parse(res.body).code,
                200,
                config.type + ' ' + (port === node ? 'baseline' : 'native'),
              );
              const log = await waitLog(start);
              assert.equal(log.status, 0);
              assert.equal(log.notifyType, config.type);
              assert.equal(
                received.length,
                config.type === 'weWorkApp' ? 2 : 1,
              );
              result.push({ res, log, requests: received.slice() });
              if (port === native)
                nativeResponses.confirm('PUT ' + notify, res);
            }
            assert.deepEqual(result[1], result[0]);
            modes.add(config.type);
          });
        }
        if (fixture.secure) assert.equal(modes.size, 25);
        t.diagnostic(
          modes.size +
            ' notification modes compared, ' +
            cases.length +
            ' cases',
        );
      },
    );
    await t.test(
      'validation, localized rejection, no redirects, request limits and bounded delivery audits',
      async () => {
        await change(webhook('/reject'));
        for (const value of [
          {},
          { title: 'x' },
          { ...body, extra: 1 },
          { title: 1, content: 'ok' },
        ]) {
          const expected = await put(node, notify, value);
          assert.equal(expected.status, 400);
          assert.deepEqual(await put(native, notify, value), expected);
        }
        for (const lang of ['en', 'zh']) {
          await setLang(lang);
          await reference.language(lang);
          for (const path of ['/reject', '/redirect', '/closed']) {
            received.length = 0;
            await change(webhook(path));
            const original = await put(node, notify, body);
            assert.equal(JSON.parse(original.body).code, 400);
            assert.deepEqual(await put(native, notify, body), original);
            assert.equal(received.length, 2);
            assert.equal((await last()).info.status, 1);
          }
        }
        await change(webhook('/large'));
        assert.equal(
          JSON.parse((await put(native, notify, body)).body).code,
          400,
        );
        assert.equal((await last()).info.status, 1);
        await change(webhook('/audit'));
        const prior = await SystemModel.count({ where: { type: 'notifyLog' } });
        const data = { title: 'a'.repeat(600), content: 'b'.repeat(8500) };
        const res = await put(native, notify, gzipSync(JSON.stringify(data)), {
          ...auth,
          'content-encoding': 'gzip',
        });
        assert.equal(JSON.parse(res.body).code, 200);
        const info = (await last()).info;
        assert.equal(info.title.length, 512);
        assert.equal(info.content.length, 8192);
        assert.equal(
          await SystemModel.count({ where: { type: 'notifyLog' } }),
          Math.min(prior + 1, 200),
        );
      },
    );
    await t.test(
      'system-scoped applications may send but cannot change the panel notification settings',
      async () => {
        await change(webhook('/open'));
        const value = randomBytes(24).toString('hex');
        const headers = { authorization: 'Bearer ' + value };
        for (const scopes of [['system'], ['crons:read']]) {
          await shareStore.updateApps([
            {
              name: 'client',
              scopes,
              tokens: [
                { value, expiration: Math.floor(Date.now() / 1000) + 300 },
              ],
            },
          ]);
          const url = '/open/system/notify';
          const expected = await put(node, url, body, headers);
          assert.equal(expected.status, scopes[0] === 'system' ? 200 : 401);
          assert.deepEqual(await put(native, url, body, headers), expected);
          assert.equal((await put(native, configure, {}, headers)).status, 401);
        }
        await shareStore.updateApps([]);
        assert.equal(
          (await put(native, '/open/system/notify', body, headers)).status,
          401,
        );
      },
    );
    await t.test(
      'login success and rejection trigger real delivery, failure is audited and does not block login',
      async () => {
        for (const path of ['/login', '/reject']) {
          await change(webhook(path));
          const snapshots = [];
          for (const port of [node, native]) {
            await save({});
            const rows = [];
            for (const data of [{ ...creds, password: 'bad' }, creds]) {
              const start = (await last()).id;
              received.length = 0;
              const res = await call(port, data);
              assert.equal(res.status, 200);
              assert.equal(
                JSON.parse(res.body).code,
                data === creds ? 200 : 400,
              );
              const info = await waitLog(start);
              assert.equal(info.status, path === '/login' ? 0 : 1);
              assert.equal(info.notifyType, 'webhook');
              assert.equal(received.length, 1);
              assert.equal(received[0].body.message, info.content);
              assert.equal(received[0].body.title, info.title);
              info.content = info.content.replace(
                /\d{4}-\d\d-\d\d \d\d:\d\d:\d\d/,
                'TIME',
              );
              rows.push(info);
            }
            snapshots.push(rows);
          }
          assert.deepEqual(snapshots[1], snapshots[0]);
        }
      },
    );
    await t.test(
      'delayed delivery releases login and a concurrent logout prevents stale configuration writes',
      async () => {
        await save({ token });
        const slow = webhook('/slow');
        await change(slow);
        const start = (await last()).id;
        const held = fixture.hold();
        const awaitingLogin = call(native, creds);
        const socket = await held;
        let signed;
        try {
          const res = await awaitingLogin;
          signed = {
            authorization: 'Bearer ' + JSON.parse(res.body).data.token,
          };
          assert.equal(JSON.parse(res.body).code, 200);
          assert.equal((await last()).id, start);
        } finally {
          socket.end('{}');
        }
        assert.equal((await waitLog(start)).status, 0);
        await change({});
        const pending = fixture.hold();
        const probe = put(native, configure, slow, signed);
        const delayed = await pending;
        try {
          const logout = await request(
            native,
            '/api/user/logout',
            'POST',
            signed,
          );
          assert.equal(JSON.parse(logout.body).code, 200);
        } finally {
          delayed.end('{}');
        }
        assert.equal((await probe).status, 401);
        assert.deepEqual(await settings(), {});
      },
    );
    await t.test(
      'an unresponsive channel times out after login and records a failed delivery',
      async () => {
        await save({});
        await change(webhook('/slow'));
        const start = (await last()).id;
        const held = fixture.hold();
        const login = await call(native, creds);
        assert.equal(JSON.parse(login.body).code, 200);
        const socket = await held;
        try {
          assert.equal((await last()).id, start);
          const deadline = Date.now() + 15000;
          while (Date.now() < deadline && (await last()).id === start)
            await delay(200);
          const row = await last();
          assert.ok(row.id > start);
          assert.equal(row.info.status, 1);
          assert.equal(row.info.notifyType, 'webhook');
        } finally {
          socket.destroy();
        }
      },
    );
  } finally {
    await save({ token });
    await change({});
    await shareStore.updateApps([]);
    await setLang('zh');
    await reference.language('zh');
  }
};
