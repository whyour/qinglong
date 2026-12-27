const assert = require('node:assert/strict');
const { setTimeout: sleep } = require('node:timers/promises');
const http = require('node:http');
const { randomBytes } = require('node:crypto');
const { once } = require('node:events');
const SockJS = require('sockjs-client');

const prefix = '/panel/api/ws';
const heartbeat = JSON.stringify({ type: 'heartbeat' });

async function within(promise, stage) {
  let timer;
  try {
    return await Promise.race([
      promise,
      new Promise((_, reject) => {
        timer = setTimeout(
          () => reject(new Error('SockJS timeout at ' + stage)),
          4500,
        );
      }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}

async function connect(
  t,
  port,
  token,
  transport = 'websocket',
  mobile = false,
) {
  const client = new SockJS(
    'http://127.0.0.1:' + port + prefix + '?token=' + token,
    null,
    {
      transports: [transport],
      transportOptions: mobile
        ? { websocket: { headers: { 'User-Agent': 'iPhone Mobile' } } }
        : {},
    },
  );
  const events = [];
  const payloads = [];
  let receive;
  const opened = new Promise((resolve) => {
    client.onopen = () => {
      events.push('open');
      resolve();
    };
  });
  const closed = new Promise((resolve) => {
    client.onclose = ({ code, reason }) => {
      events.push('close');
      resolve({ code, reason });
    };
  });
  client.onmessage = ({ data }) => {
    payloads.push(data);
    receive?.(data);
  };
  t.after(() => client.close());
  await within(opened, transport + ' open');
  return {
    payloads,
    async echo(data = heartbeat) {
      const pending = new Promise((resolve) => {
        receive = resolve;
      });
      client.send(data);
      assert.equal(await within(pending, transport + ' echo'), data);
      receive = undefined;
    },
    async expectClose(code) {
      assert.deepEqual(await within(closed, transport + ' close'), {
        code,
        reason: 'Normal closure',
      });
      assert.deepEqual(events, ['open', 'close']);
    },
  };
}

// The WebSocket API automatically acknowledges Ping. Leave one test
// connection unacknowledged to observe the actual control and close frames.
async function idleWithoutPong(t, port, token) {
  const req = http.get({
    host: '127.0.0.1',
    port,
    path: prefix + '/123/IdleTab/websocket?token=' + token,
    headers: {
      Upgrade: 'websocket',
      Connection: 'Upgrade',
      'Sec-WebSocket-Key': randomBytes(16).toString('base64'),
      'Sec-WebSocket-Version': '13',
    },
  });
  t.after(() => req.destroy());
  const [, socket, head] = await once(req, 'upgrade');
  t.after(() => socket.destroy());
  const start = Date.now();
  const close = 'c[3000,"No response from heartbeat"]';
  // Unmasked server frames: text "o", empty Ping, short text close event.
  const expected = Buffer.concat([
    Buffer.from([0x81, 1, 0x6f, 0x89, 0, 0x81, close.length]),
    Buffer.from(close),
  ]);
  let data = head;
  for await (const chunk of socket) {
    data = Buffer.concat([data, chunk]);
    if (data.length >= expected.length) break;
  }
  assert.deepEqual(data.subarray(0, expected.length), expected);
  assert.ok(Date.now() - start >= 34000);
}

async function idleHttpPoll(port, token) {
  const url =
    'http://127.0.0.1:' + port + prefix + '/123/IdlePoll/xhr?token=' + token;
  const poll = async () => {
    const response = await fetch(url, {
      method: 'POST',
      signal: AbortSignal.timeout(32000),
    });
    assert.equal(response.status, 200);
    return response.text();
  };
  assert.equal(await poll(), 'o\n');
  const start = Date.now();
  assert.equal(await poll(), 'h\n');
  assert.ok(Date.now() - start >= 24000);
}

module.exports = async (t, { addresses, token, save, sign, request }) => {
  const { SystemModel } = require('../../../back/data/system');
  const { shareStore } = require('../../../back/shared/store');
  const ports = [addresses.node, addresses.native];
  const future = () => Math.floor(Date.now() / 1000) + 3600;
  const mobile = sign({ exp: future(), data: 'mobile' });
  const seed = {
    tokens: { desktop: [{ value: token }], mobile: [{ value: mobile }] },
  };
  const auth = { authorization: 'Bearer ' + token, 'user-agent': 'X11' };
  const reset = async () => {
    await save(seed);
    await SystemModel.destroy({ where: { type: 'authConfig' } });
    await SystemModel.create({
      type: 'authConfig',
      info: await shareStore.getAuthInfo(),
    });
  };

  await t.test(
    'SockJS discovery and preflight under the configured base',
    async () => {
      for (const port of ports) {
        const info = await request(port, prefix + '/info', 'GET');
        assert.equal(info.status, 200);
        const { entropy, ...features } = JSON.parse(info.body);
        assert.ok(Number.isInteger(entropy));
        assert.deepEqual(features, {
          websocket: true,
          origins: ['*:*'],
          cookie_needed: false,
        });
        assert.equal(
          (await request(port, prefix + '/info', 'OPTIONS')).status,
          204,
        );
        assert.equal(
          (await request(port, prefix + '/123/AbC/xhr_send', 'OPTIONS')).status,
          204,
        );
        assert.notEqual(
          (await request(port, '/api/ws/info', 'GET')).status,
          200,
        );
      }
    },
  );

  for (const transport of [
    'websocket',
    'xhr-polling',
    'xhr-streaming',
    'eventsource',
  ]) {
    await t.test(
      'SockJS ' +
        transport +
        ' heartbeat, Unicode and invalid credential close frame',
      async (t) => {
        await save({ token });
        for (const port of ports) {
          const session = await connect(t, port, token, transport);
          // The baseline installs its listener after an asynchronous Keyv read.
          await sleep(100);
          await session.echo();
          await session.echo(
            JSON.stringify({ action: 'subscribe', topic: 'manuallyRunScript' }),
          );
          await session.echo('日志\n": 青龙');
          const denied = await connect(t, port, 'invalid', transport);
          await denied.expectClose('404');
          assert.deepEqual(denied.payloads, []);
        }
      },
    );
  }

  await t.test(
    'SockJS refuses wrong platform, wrong signature, invalid dates and revoked sessions',
    async (t) => {
      for (const invalid of [
        sign({ exp: future() }, 'HS384', 'other-key'),
        sign({ exp: future() }, 'HS256'),
        sign({}),
        sign({ exp: 1 }),
        sign({ exp: future(), nbf: future() + 10 }),
      ]) {
        await save({ token: invalid });
        for (const port of ports)
          await (await connect(t, port, invalid)).expectClose('404');
      }
      await save({ tokens: { mobile: token } });
      for (const port of ports)
        await (await connect(t, port, token)).expectClose('404');
      await save({ tokens: {} });
      for (const port of ports)
        await (await connect(t, port, token)).expectClose('404');
    },
  );

  await t.test(
    'SockJS active tabs close after their Keyv membership expires without HTTP writes',
    async (t) => {
      await save({
        tokens: {
          desktop: [{ value: token, expiration: Date.now() / 1000 + 2 }],
        },
      });
      const peers = await Promise.all(
        ports.map((port) => connect(t, port, token)),
      );
      await sleep(100);
      await Promise.all(peers.map((p) => p.echo()));
      await Promise.all(peers.map((p) => p.expectClose('401')));
    },
  );

  await t.test(
    'SockJS device logout closes matching tabs and keeps mobile connected',
    async (t) => {
      for (const port of ports) {
        await reset();
        const first = await connect(t, port, token);
        const second = await connect(t, port, token, 'xhr-polling');
        const other = await connect(t, port, mobile, 'websocket', true);
        await sleep(100);
        await first.echo();
        await second.echo('second');
        await other.echo('mobile');
        const result = await request(port, '/api/user/logout', 'POST', auth);
        assert.equal(result.status, 200);
        assert.equal(JSON.parse(result.body).code, 200);
        await Promise.all([
          first.expectClose('401'),
          second.expectClose('401'),
        ]);
        await other.echo('still connected');
        assert.deepEqual(first.payloads, [heartbeat]);
        assert.deepEqual(second.payloads, ['second']);
        assert.deepEqual(other.payloads, ['mobile', 'still connected']);
      }
    },
  );

  await t.test(
    'SockJS credential rotation closes desktop and mobile sessions',
    async (t) => {
      for (const port of ports) {
        await reset();
        const desktop = await connect(t, port, token);
        const phone = await connect(t, port, mobile, 'websocket', true);
        await sleep(100);
        await Promise.all([desktop.echo(), phone.echo()]);
        const response = await request(
          port,
          '/api/user',
          'PUT',
          { ...auth, 'content-type': 'application/json' },
          JSON.stringify({
            username: 'fixture-rotate',
            password: 'fixture-rotated',
          }),
        );
        assert.equal(response.status, 200);
        assert.equal(JSON.parse(response.body).code, 200);
        await Promise.all([
          desktop.expectClose('401'),
          phone.expectClose('401'),
        ]);
      }
    },
  );
  await t.test(
    'SockJS raw WebSocket endpoint returns unframed text',
    async (t) => {
      await save({ tokens: { desktop: token } });
      for (const port of ports) {
        const ws = new WebSocket(
          'ws://127.0.0.1:' + port + prefix + '/websocket?token=' + token,
        );
        t.after(() => ws.close());
        const incoming = new Promise((resolve) => {
          ws.onmessage = (event) => resolve(event.data);
        });
        await within(
          new Promise((resolve) => {
            ws.onopen = resolve;
          }),
          'raw open',
        );
        await sleep(100);
        ws.send(heartbeat);
        assert.equal(await within(incoming, 'raw echo'), heartbeat);
      }
    },
  );

  await t.test(
    'Native SockJS HTTP session stays bound to its original token and platform',
    async () => {
      await save(seed);
      const path = prefix + '/000/SessionA/';
      const post = (method, key, headers = {}, body) =>
        request(
          addresses.native,
          path + method + '?token=' + key,
          'POST',
          headers,
          body,
        );
      assert.equal((await post('xhr', token)).body, 'o\n');
      assert.equal(
        (await post('xhr', mobile, { 'user-agent': 'iPhone' })).status,
        404,
      );
      assert.equal(
        (
          await post(
            'xhr_send',
            token,
            { 'user-agent': 'iPhone' },
            '["invalid"]',
          )
        ).status,
        404,
      );
      assert.equal((await post('xhr_send', token, {}, '["ok"]')).status, 204);
      assert.equal((await post('xhr', token)).body, 'a["ok"]\n');
    },
  );
  await t.test(
    'SockJS disabling two-factor authentication invalidates all connected devices',
    async (t) => {
      for (const port of ports) {
        await save({
          ...seed,
          twoFactorActivated: true,
          twoFactorSecret: 'fixture',
        });
        await SystemModel.destroy({ where: { type: 'authConfig' } });
        const tab = await connect(t, port, token, 'xhr-streaming');
        const phone = await connect(t, port, mobile, 'websocket', true);
        await sleep(100);
        await Promise.all([tab.echo(), phone.echo()]);
        const result = await request(
          port,
          '/panel/api/user/two-factor/deactivate/',
          'PUT',
          auth,
        );
        assert.equal(result.status, 200);
        assert.equal(JSON.parse(result.body).code, 200);
        await Promise.all([tab.expectClose('401'), phone.expectClose('401')]);
      }
    },
  );

  await t.test(
    'SockJS signed expiration is rechecked even if the legacy token remains stored',
    async (t) => {
      const expires = sign({ exp: Math.floor(Date.now() / 1000) + 3 });
      await save({ token: expires });
      const peers = await Promise.all(
        ports.map((port) => connect(t, port, expires)),
      );
      await sleep(100);
      await Promise.all(peers.map((peer) => peer.echo()));
      await Promise.all(peers.map((peer) => peer.expectClose('401')));
      assert.equal((await shareStore.getAuthInfo()).token, expires);
    },
  );

  await t.test(
    'SockJS idle WebSockets require Pong while idle HTTP polls receive text heartbeats',
    { timeout: 48000 },
    async (t) => {
      await save({ token });
      await Promise.all(
        ports.map(async (port) => {
          const responsive = await connect(t, port, token);
          await Promise.all([
            idleWithoutPong(t, port, token),
            idleHttpPoll(port, token),
          ]);
          await responsive.echo();
        }),
      );
    },
  );

  await save({ token });
};
