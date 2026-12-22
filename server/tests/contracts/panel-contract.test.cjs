const assert = require('node:assert/strict');
const { spawn, execFileSync } = require('node:child_process');
const { randomBytes } = require('node:crypto');
const { once } = require('node:events');
const fs = require('node:fs/promises');
const http = require('node:http');
const path = require('node:path');
const os = require('node:os');
const readline = require('node:readline');
const test = require('node:test');
const jwt = require('jsonwebtoken');

function request(address, pathname, method, headers = {}, body) {
  const destination =
    typeof address === 'number'
      ? { host: '127.0.0.1', port: address }
      : { socketPath: address };
  return new Promise((resolve, reject) => {
    const req = http.request(
      {
        ...destination,
        path: pathname,
        method,
        headers:
          body === undefined
            ? headers
            : { 'content-length': Buffer.byteLength(body), ...headers },
      },
      (res) => {
        const chunks = [];
        res.on('data', (chunk) => chunks.push(chunk));
        res.on('error', reject);
        res.on('end', () =>
          resolve({
            status: res.statusCode,
            body: Buffer.concat(chunks).toString(),
            contentType: res.headers['content-type'],
            length: res.headers['content-length'],
            etag: res.headers.etag,
          }),
        );
      },
    );
    req.on('error', reject);
    req.setTimeout(8000, () => req.destroy(new Error('Request timed out')));
    req.end(body);
  });
}

test(
  'production Node and Rust panel reads share the live panel session contract',
  { timeout: 300000 },
  async (t) => {
    const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-panel-'));
    const secret = randomBytes(32).toString('hex');
    const probePort = http.createServer().listen(0, '127.0.0.1');
    await once(probePort, 'listening');
    const grpcPort = probePort.address().port;
    await new Promise((resolve) => probePort.close(resolve));
    Object.assign(process.env, {
      GRPC_PORT: String(grpcPort),
      BIND_HOST: '127.0.0.1',
      BIND_HOST_GRPC: '127.0.0.1',
      QL_DIR: dir,
      QL_DATA_DIR: dir,
      JWT_SECRET: secret,
      NODE_ENV: 'production',
      QlBaseUrl: '/panel',
    });
    delete process.env.QL_EXPERIMENTAL_RUST_HTTP_SOCKET;
    delete process.env.JWT_EXPIRES_IN;
    process.env.QL_IP_REGION_DIR ||= path.resolve(
      path.dirname(require.resolve('ip2region')),
      '../../data',
    );
    await fs.mkdir(path.join(dir, 'db'));
    await fs.writeFile(path.join(dir, '.env'), '');
    require('reflect-metadata');
    const express = require('express');
    const { Container } = require('typedi');
    const { sequelize } = require('../../../back/data');
    const { CrontabViewModel } = require('../../../back/data/cronView');
    const { shareStore, keyvStore } = require('../../../back/shared/store');
    const { setLang } = require('../../../back/shared/i18n');
    const { default: loader } = require('../../../back/loaders/express');
    Container.set('logger', console);
    const servers = [];
    const addresses = {};
    const referenceRoot =
      process.env.QL_PANEL_BASELINE_ROOT || path.resolve(__dirname, '../../..');
    let reference;
    let child;
    let exited;
    let native;
    let nativeExit;
    const stopRust = async () => {
      if (child && child.exitCode === null && !child.signalCode)
        child.kill('SIGTERM');
      if (exited) await exited;
    };
    t.after(async () => {
      if (native && native.exitCode === null && !native.signalCode)
        native.kill('SIGTERM');
      if (nativeExit) await nativeExit;
      await stopRust();
      await reference?.stop();
      await Promise.all(
        servers.map(
          (server) => new Promise((resolve) => server.close(resolve)),
        ),
      );
      await keyvStore.disconnect();
      await sequelize.close();
      await fs.rm(dir, { recursive: true, force: true });
    });
    await sequelize.sync();
    await require('../../../back/data/system').SystemModel.create({
      type: 'notification',
      info: {},
    });
    const profile = {
      username: ':fixture',
      avatar: '/avatar/青.png',
      twoFactorActivated: false,
    };
    const user = {
      ...profile,
      password: 'fixture-private',
      twoFactorSecret: 'private-seed',
    };
    await shareStore.updateAuthInfo(user);
    const binary =
      process.env.QL_SHADOW_BIN ||
      path.join(__dirname, '../../target/release/qinglong-server');
    child = spawn(binary, ['--panel', path.join(dir, 'db/database.sqlite')], {
      stdio: ['ignore', 'pipe', 'inherit'],
    });
    exited = once(child, 'exit');
    const lines = readline.createInterface({ input: child.stdout });
    const socket = await Promise.race([
      once(lines, 'line').then(([s]) => s),
      exited.then(() => {
        throw new Error('Rust panel failed to start');
      }),
    ]);
    assert.equal((await fs.stat(path.dirname(socket))).mode & 0o777, 0o700);
    const scripts = require('./script-contract.cjs');
    const task = await scripts.prepare(dir, referenceRoot);
    native = spawn(
      binary,
      ['--http', path.join(dir, 'db/database.sqlite'), '0'],
      {
        env: { ...process.env, QL_EXPERIMENTAL_SCRIPT_TASK: task },
        stdio: ['ignore', 'pipe', 'inherit'],
      },
    );
    nativeExit = once(native, 'exit');
    const nativeLines = readline.createInterface({ input: native.stdout });
    const [listen] = await Promise.race([
      once(nativeLines, 'line'),
      nativeExit.then(() => {
        throw Error('native HTTP startup failed');
      }),
    ]);
    assert.match(listen, /^127\.0\.0\.1:\d+$/);
    addresses.native = Number(listen.split(':')[1]);
    await setLang('zh');
    const originalPath = process.env.PATH;
    try {
      process.env.PATH = path.dirname(task) + path.delimiter + originalPath;
      reference = await require('./reference-panel.cjs')(referenceRoot);
    } finally {
      process.env.PATH = originalPath;
    }
    addresses.node = reference.port;
    process.env.QL_EXPERIMENTAL_RUST_HTTP_SOCKET = socket;
    const app = express();
    loader({ app });
    const server = app.listen(0, '127.0.0.1');
    servers.push(server);
    await once(server, 'listening');
    addresses.experiment = server.address().port;
    let registered = [];
    const denials = new Set();
    const nativeSuccess = new Set();
    const nativeDenials = new Set();
    const observations = new Map();
    // Call only after the response and, for writes, the persisted effects
    // have been checked. HTTP 200 alone includes failed login and OTP attempts.
    const nativeResponses = {
      record(key, res) {
        if (!observations.has(key)) observations.set(key, new Set());
        observations.get(key).add(res.status);
      },
      confirmBinary(key, res, expected) {
        this.record(key, res);
        assert.equal(res.status, 200, key);
        assert.ok(expected.length > 0 && res.body.equals(expected), key);
        assert.match(res.headers['content-disposition'], /^attachment;/);
        nativeSuccess.add(key);
      },
      confirm(key, res) {
        this.record(key, res);
        assert.equal(res.status, 200, key);
        const body = JSON.parse(res.body);
        assert.equal(body.code, 200, key);
        assert.notEqual(body.data, false, key);
        nativeSuccess.add(key);
      },
    };
    const compare = async (pathname, headers, expected, method = 'GET') => {
      const [original, experiment] = await Promise.all(
        ['node', 'experiment'].map((name) =>
          request(addresses[name], pathname, method, headers),
        ),
      );
      assert.equal(original.status, expected, 'Node status: ' + original.body);
      assert.deepEqual(experiment, original);
      const route = pathname
        .split('?')[0]
        .replace(/^\/panel/, '')
        .replace(/\/$/, '');
      if (
        [
          '/api/user',
          '/api/user/ip-blacklist',
          '/api/user/notification',
          '/api/apps',
          '/api/crons/views',
          '/api/env.js',
        ].includes(route) &&
        ['GET', 'HEAD'].includes(method)
      ) {
        const direct = await request(
          addresses.native,
          pathname,
          method,
          headers,
        );
        assert.deepEqual(direct, original, 'native ' + method + ' ' + pathname);
        const key = method + ' ' + route;
        if (
          method === 'GET' &&
          direct.status === 200 &&
          route !== '/api/env.js'
        )
          nativeResponses.confirm(key, direct);
        else nativeResponses.record(key, direct);
      }
      return (
        original.body &&
        (original.contentType?.startsWith('application/json')
          ? JSON.parse(original.body)
          : original.body)
      );
    };
    const now = Math.floor(Date.now() / 1000);
    const sign = (claims, algorithm = 'HS384', key = secret) =>
      jwt.sign(claims, key, { algorithm });
    const token = sign({ exp: now + 3600 });
    const auth = { authorization: 'Bearer ' + token };
    const save = (info) => shareStore.updateAuthInfo({ ...user, ...info });
    const who = '/api/user';
    const views = '/api/crons/views';
    await scripts.exercise(t, {
      sign,
      addresses,
      request,
      token,
      auth,
      save,
      dir,
      nativeResponses,
    });
    await require('./history-contract.cjs')(t, {
      addresses,
      request,
      token,
      auth,
      save,
      dir,
      nativeResponses,
      reference,
      setLang,
    });
    await require('./data-contract.cjs')(t, {
      addresses,
      request,
      token,
      auth,
      save,
      dir,
      nativeResponses,
      reference,
      setLang,
      referenceRoot,
      sequelize,
    });
    await require('./storage-contract.cjs')(t, {
      addresses,
      request,
      token,
      auth,
      save,
      dir,
      nativeResponses,
      reference,
      setLang,
      referenceRoot,
      sequelize,
    });
    await t.test(
      'profile allowlist, Keyv escaping, HEAD, ETag and base URL',
      async () => {
        await save({
          tokens: { desktop: [{ value: token, expiration: now + 3600 }] },
        });
        for (const p of [who, who + '/', '/panel/api/user?tab=info']) {
          assert.deepEqual((await compare(p, auth, 200)).data, profile);
        }
        await compare(
          '/panel/api/user',
          { authorization: 'Bearer desktop-' + token },
          200,
        );
        await compare(
          '/panel/api/user',
          { authorization: 'Basic fixture' },
          401,
        );
        await compare(
          '/panel/api/user',
          { authorization: 'bearer ' + token },
          401,
        );
        await compare(who, auth, 200, 'HEAD');
        const first = await request(addresses.node, who, 'GET', auth);
        await compare(who, { ...auth, 'if-none-match': first.etag }, 304);
      },
    );
    await t.test(
      'empty and populated live views match the Sequelize projection',
      async () => {
        assert.deepEqual((await compare(views, auth, 200)).data, []);
        await CrontabViewModel.create({
          name: '夜间',
          position: 9,
          filters: [],
          sorts: [],
        });
        assert.equal(
          (await compare(views + '/?q=1', auth, 200)).data[0].name,
          '夜间',
        );
        await compare(views, auth, 200, 'HEAD');
      },
    );
    await t.test(
      'platform and legacy session formats, edits and revocation',
      async () => {
        await save({ tokens: { mobile: token } });
        await compare(who, { ...auth, 'user-agent': 'iPhone Mobile' }, 200);
        await compare(who, { ...auth, 'user-agent': 'Macintosh Mobile' }, 401);
        await save({ token });
        await compare(who, { ...auth, 'user-agent': 'OpenHarmony' }, 200);
        await save({
          tokens: { desktop: [{ value: token, expiration: now - 1 }] },
        });
        await compare(who, auth, 401);
        await save({ tokens: { desktop: [{ value: token }] } });
        await compare(views, auth, 200);
        await save({ tokens: {} });
        await compare(views, auth, 401);
      },
    );
    await t.test(
      'signature, algorithm, numeric dates and production localization',
      async () => {
        for (const invalid of [
          sign({ exp: now - 1 }),
          sign({ exp: now + 3600, nbf: now + 300 }),
          sign({}),
          sign({ exp: now + 3600 }, 'HS256'),
          sign({ exp: now + 3600 }, 'HS384', 'fixture-other'),
        ]) {
          await save({ token: invalid });
          await compare(who, { authorization: 'Bearer ' + invalid }, 401);
        }
        await save({ token });
        for (const lang of ['zh', 'en']) {
          await setLang(lang);
          await reference.language(lang);
          for (const header of [
            '',
            'Basic fixture',
            'Bearer',
            'Bearer invalid',
            'bearer ' + token,
            'Bearer desktop-' + token,
          ]) {
            await compare(views, { authorization: header }, 401);
          }
        }
      },
    );
    await t.test(
      'native HTTP serves the public environment and authenticated IP projections',
      async () => {
        for (const base of ['', '/panel']) {
          const script = await compare(base + '/api/env.js', {}, 200);
          assert.match(script, /window.__ENV__QlBaseUrl="\/panel\/"/);
          assert.ok(!script.includes(secret));
          await compare(base + '/api/env.js', {}, 200, 'HEAD');
          await save({
            token,
            blockedIps: [
              ' ::FFFF:192.0.2.8 ',
              '192.0.2.8',
              '[fe80::1%eth0]',
              '::1',
              '::ffff:192.0.2.8',
              '',
            ],
          });
          assert.deepEqual(
            (await compare(base + '/api/user/ip-blacklist/', auth, 200)).data,
            ['192.0.2.8', 'fe80::1', '::1'],
          );
        }
        for (const url of ['/panel/v1/session', '/panel/v1/password/check']) {
          assert.equal(
            (await request(addresses.native, url, 'GET', auth)).status,
            404,
          );
        }
        assert.equal(
          (
            await request(
              addresses.native,
              '/panel/v1/password/check',
              'POST',
              { 'content-type': 'application/json' },
              '{}',
            )
          ).status,
          404,
        );
      },
    );
    await t.test(
      'registered protected methods require a session before business dispatch',
      async (t) => {
        const inventory = path.join(dir, 'routes.json');
        execFileSync(
          process.execPath,
          [
            '-r',
            'ts-node/register/transpile-only',
            path.join(__dirname, 'route-inventory.cjs'),
            inventory,
          ],
          { timeout: 30000 },
        );
        const rows = JSON.parse(await fs.readFile(inventory, 'utf8'));
        registered = rows;
        const { apiWhiteList } = require('../../../back/config').default;
        const protectedRows = rows.filter(
          (row) => !apiWhiteList.includes(row.path),
        );
        assert.equal(rows.length, 163);
        for (const row of protectedRows) {
          const url = row.path.replace(/:\w+/g, '1');
          const original = await request(addresses.node, url, row.method);
          const candidate = await request(
            addresses.experiment,
            url,
            row.method,
          );
          assert.equal(original.status, 401, row.method + ' ' + row.path);
          assert.deepEqual(candidate, original, row.method + ' ' + row.path);
          denials.add(row.method + ' ' + row.path);
        }
        t.diagnostic(
          protectedRows.length +
            ' protected method/path pairs matched across ' +
            new Set(rows.map((r) => r.module)).size +
            ' modules',
        );
      },
    );
    await t.test(
      'ordinary protected reads and mutations use the Rust session gate',
      async () => {
        await save({ token, blockedIps: [] });
        const headers = { ...auth, 'content-type': 'application/json' };
        for (const method of ['PUT', 'DELETE']) {
          const perform = (port) =>
            request(
              port,
              '/api/user/ip-blacklist',
              method,
              headers,
              JSON.stringify({ ip: '192.0.2.21' }),
            );
          await save({
            token,
            blockedIps: method === 'DELETE' ? ['192.0.2.21'] : [],
          });
          const original = await perform(addresses.node);
          await save({
            token,
            blockedIps: method === 'DELETE' ? ['192.0.2.21'] : [],
          });
          const candidate = await perform(addresses.experiment);
          assert.equal(JSON.parse(original.body).code, 200);
          assert.deepEqual(candidate, original);
          const expected = method === 'PUT' ? ['192.0.2.21'] : [];
          assert.deepEqual(
            (await compare('/api/user/ip-blacklist', auth, 200)).data,
            expected,
          );
        }
      },
    );
    await t.test(
      'Open API read scopes retain their Node authorization policy',
      async () => {
        const value = randomBytes(32).toString('hex');
        await shareStore.updateApps([
          {
            name: 'fixture',
            scopes: ['crons:read'],
            tokens: [{ value, expiration: now + 3600 }],
          },
        ]);
        const header = { authorization: 'Bearer ' + value };
        await compare('/open/crons/views', header, 200);
        await compare('/open/envs', header, 401);
        await shareStore.updateApps([]);
        await compare('/open/crons/views', header, 401);
      },
    );
    await t.test(
      'native open reads enforce namespace, built-in system, live expiry, revocation and panel fallback',
      async () => {
        const value = randomBytes(32).toString('hex');
        const headers = { authorization: 'Bearer ' + value };
        const views = '/open/crons/views';
        const notify = '/open/system/notify-log';
        const check = async (path, header, expected, method = 'GET') => {
          const original = await request(addresses.node, path, method, header);
          assert.equal(original.status, expected, path);
          assert.deepEqual(
            await request(addresses.native, path, method, header),
            original,
            path,
          );
        };
        const configure = (name, scopes, expiration = now + 3600) =>
          shareStore.updateApps([
            { name, scopes, tokens: [{ value, expiration }] },
          ]);
        await save({ token });
        try {
          await configure('reader', ['crons:read']);
          await check(views, headers, 200);
          await check('/panel' + views + '/', headers, 200, 'HEAD');
          await check(views, { authorization: 'Bearer desktop-' + value }, 200);
          await check(views, {}, 401);
          await check(views, auth, 200);
          await check(notify, headers, 401);
          await check('/api/crons/views', headers, 401);
          await configure('ordinary', ['crons', 'system']);
          await check(views, headers, 200);
          await check(notify, headers, 401);
          await configure('system', ['system']);
          await check(notify, headers, 200);
          await check(views, headers, 401);
          await configure('reader', ['crons:read'], now - 30);
          await check(views, headers, 401);
          await shareStore.updateApps([]);
          await check(views, headers, 401);
          await save({ tokens: {} });
          await check(views, auth, 401);
        } finally {
          await shareStore.updateApps([]);
        }
      },
    );
    await t.test(
      'credential verification preserves legacy and scrypt formats and the two-factor challenge',
      async () => {
        const { hashPassword } = require('../../../back/shared/password');
        const { authenticator } = require('@otplib/preset-default');
        const seed = authenticator.generateSecret();
        const expected = '口令:fixture';
        const stored = await hashPassword(expected);
        const credentials = { username: user.username, password: expected };
        const send = (port, route, body) =>
          request(
            port,
            '/api/user/' + route,
            route === 'login' ? 'POST' : 'PUT',
            { 'content-type': 'application/json' },
            JSON.stringify(body),
          );
        for (const port of [addresses.node, addresses.experiment]) {
          await save({
            password: stored,
            twoFactorActivated: true,
            twoFactorSecret: seed,
          });
          assert.equal(
            JSON.parse(
              (
                await send(port, 'login', {
                  ...credentials,
                  password: 'incorrect',
                })
              ).body,
            ).code,
            400,
          );
          assert.equal(
            JSON.parse((await send(port, 'login', credentials)).body).code,
            420,
          );
          await require('./account-contract.cjs').freshSlot();
          const success = await send(port, 'two-factor/login', {
            ...credentials,
            code: authenticator.generate(seed),
          });
          const reply = JSON.parse(success.body);
          assert.equal(reply.code, 200);
          await compare(
            who,
            { authorization: 'Bearer ' + reply.data.token },
            200,
          );
        }
      },
    );
    await t.test(
      'Node login, current session and logout are compatible across the handoff',
      async () => {
        await save({});
        const local = addresses.experiment;
        const login = await request(
          local,
          '/api/user/login',
          'POST',
          { 'content-type': 'application/json' },
          JSON.stringify({ username: user.username, password: user.password }),
        );
        assert.equal(login.status, 200);
        const body = JSON.parse(login.body);
        assert.equal(body.code, 200, body.message);
        const issued = { authorization: 'Bearer ' + body.data.token };
        await compare(who, issued, 200);
        const logout = await request(local, '/api/user/logout', 'POST', issued);
        assert.equal(JSON.parse(logout.body).code, 200);
        await compare(who, issued, 401);
      },
    );
    await require('./login-policy-contract.cjs')(t, {
      addresses,
      request,
      save,
      sign,
      now,
      nativeResponses,
      socket,
      user,
      reference,
      setLang,
    });
    await require('./native-account-contract.cjs')(t, {
      addresses,
      request,
      save,
      sign,
      now,
      nativeResponses,
      dir,
      binary,
    });
    await require('./account-contract.cjs')(t, {
      addresses,
      compare,
      request,
      save,
      user,
      secret,
      dir,
      socket,
    });
    await require('./native-two-factor-contract.cjs')(t, {
      addresses,
      request,
      save,
      sign,
      now,
      nativeResponses,
      user,
    });
    await require('./native-login-contract.cjs')(t, {
      addresses,
      request,
      save,
      user,
      nativeResponses,
      secret,
      setLang,
      reference,
    });
    await require('./notification-contract.cjs')(t, {
      addresses,
      save,
      user,
      token,
      auth,
      request,
      nativeResponses,
      reference,
      setLang,
    });
    await require('./avatar-contract.cjs')(t, {
      addresses,
      save,
      token,
      auth,
      request,
      nativeResponses,
      dir,
      setLang,
      reference,
    });
    await require('./application-contract.cjs')(t, {
      addresses,
      auth,
      token,
      save,
      request,
      dir,
      binary,
      nativeResponses,
      reference,
      setLang,
    });
    await require('./realtime-contract.cjs')(t, {
      addresses,
      token,
      save,
      sign,
      request,
    });
    await t.test(
      'all migrated protected methods deny unauthenticated requests directly on the native listener',
      async () => {
        for (const { method, path } of registered) {
          const key = method + ' ' + path;
          if (!denials.has(key) || !nativeSuccess.has(key)) continue;
          const url = path.replace(/:\w+/g, '1');
          const original = await request(addresses.node, url, method);
          const native = await request(addresses.native, url, method);
          assert.equal(original.status, 401, key);
          assert.deepEqual(native, original, key);
          nativeResponses.record(key, native);
          nativeDenials.add(key);
        }
      },
    );
    await t.test(
      'private panel only exposes protected reads, socket loss fails closed',
      async () => {
        assert.equal(
          (await request(socket, '/api/crons/views', 'GET', auth)).status,
          404,
        );
        assert.equal(
          (await request(socket, '/panel/v1/user', 'GET')).status,
          401,
        );
        await save({ token });
        await stopRust();
        const local = addresses.experiment;
        for (const p of [who, views])
          assert.equal((await request(local, p, 'GET', auth)).status, 503);
        assert.equal(
          (await request(local, '/api/user/login-log', 'GET', auth)).status,
          503,
        );
        const before = await shareStore.getAuthInfo();
        const refused = await request(
          local,
          '/api/user/login',
          'POST',
          { 'content-type': 'application/json' },
          JSON.stringify({ username: user.username, password: user.password }),
        );
        assert.equal(refused.status, 503);
        assert.deepEqual(await shareStore.getAuthInfo(), before);
        await compare('/open/user', auth, 200);
        await compare('/api/USER', {}, 400);
        await compare('/api/env.js', {}, 200, 'HEAD');
      },
    );
    await t.test(
      'native reads survive after both Node HTTP listeners close',
      async () => {
        await save({ token });
        await reference.stop();
        for (const server of servers.splice(0))
          await new Promise((resolve) => server.close(resolve));
        for (const url of [
          who,
          views,
          '/api/user/ip-blacklist',
          '/api/user/notification',
          '/api/apps',
          '/api/env.js',
        ]) {
          assert.equal(
            (await request(addresses.native, url, 'GET', auth)).status,
            200,
            url,
          );
        }
        await save({ tokens: {} });
        assert.equal(
          (await request(addresses.native, who, 'GET', auth)).status,
          401,
        );
      },
    );

    await t.test(
      'Storage and logs operate with both Node HTTP listeners closed and report scheduler loss',
      async () => {
        await save({ token });
        const port = addresses.native;
        const name = 'native-only.log';
        const file = path.join(dir, 'log', name);
        await fs.writeFile(file, '本地日志\n');
        const detail = await request(
          port,
          '/api/logs/detail?follow=true&file=' + name,
          'GET',
          auth,
        );
        assert.equal(detail.status, 200);
        assert.equal(JSON.parse(detail.body).data, '本地日志\n');
        const send = (url, method, body) =>
          request(
            port,
            url,
            method,
            { ...auth, 'content-type': 'application/json' },
            JSON.stringify(body),
          );
        const deleted = await send('/api/logs', 'DELETE', { filename: name });
        assert.equal(JSON.parse(deleted.body).code, 200);
        await assert.rejects(fs.stat(file), { code: 'ENOENT' });
        const root = path.join(dir, 'dep_cache', 'node');
        await fs.mkdir(root, { recursive: true });
        await fs.writeFile(path.join(root, 'package'), 'standalone');
        const zero = {
          runningInstanceRetentionDays: 0,
          cronStatRetentionDays: 0,
          dependenceCacheTypes: ['node'],
          compactDatabase: true,
        };
        const url = '/api/system/storage-retention/';
        const preview = await send(url + 'preview', 'POST', zero);
        assert.equal(JSON.parse(preview.body).data.dependenceCacheBytes, 10);
        const result = await send(url + 'cleanup', 'POST', {
          ...zero,
          confirmation: 'CLEAN',
        });
        assert.equal(result.status, 200);
        const data = JSON.parse(result.body).data;
        assert.equal(data.compactedDatabase, false);
        assert.equal(data.deleted.dependenceCacheBytes, 10);
        await assert.rejects(fs.stat(root), { code: 'ENOENT' });
        const health = await request(port, '/api/health', 'GET');
        assert.equal(health.status, 503);
        assert.deepEqual(JSON.parse(health.body).data.services, {
          http: true,
          grpc: false,
        });
        await save({ tokens: {} });
      },
    );

    await t.test(
      'native login refuses mixed WAL without changing the legacy session or either journal mode',
      async () => {
        await save({ token });
        const current = await shareStore.getAuthInfo();
        const before = await sequelize.query(
          "SELECT info FROM Auths WHERE type='authConfig'",
        );
        const mode = async (suffix) => {
          const [rows] = await sequelize.query('PRAGMA journal_mode' + suffix);
          return rows[0].journal_mode;
        };
        const original = await mode('');
        assert.ok(['delete', 'persist', 'truncate'].includes(original));
        try {
          assert.equal(await mode('=WAL'), 'wal');
          const result = await request(
            addresses.native,
            '/api/user/login',
            'POST',
            { 'content-type': 'application/json' },
            JSON.stringify({
              username: user.username,
              password: user.password,
            }),
          );
          assert.equal(result.status, 500);
          assert.equal(await mode(''), 'wal');
          assert.deepEqual(await shareStore.getAuthInfo(), current);
          const [after] = await sequelize.query(
            "SELECT info FROM Auths WHERE type='authConfig'",
          );
          assert.deepEqual(after, before[0]);
        } finally {
          assert.equal(await mode('=' + original), original);
        }
      },
    );
    await t.test(
      'native login survives SIGKILL, retains OTP replay state and hands the session and revocation back to develop',
      async (t) => {
        // Both Node HTTP listeners and the private Rust socket are already down.
        const { authenticator } = require('@otplib/preset-default');
        const seed = authenticator.generateSecret();
        const creds = { username: user.username, password: user.password };
        const headers = {
          'content-type': 'application/json',
          'user-agent': 'X11',
          'x-forwarded-for': '192.0.2.93',
        };
        const submit = async (port, code) => {
          const res = await request(
            port,
            '/api/user/' + (code ? 'two-factor/login' : 'login'),
            code ? 'PUT' : 'POST',
            headers,
            JSON.stringify({ ...creds, code }),
          );
          assert.equal(res.status, 200);
          return JSON.parse(res.body);
        };
        await save({ twoFactorActivated: true, twoFactorSecret: seed });
        assert.equal((await submit(addresses.native)).code, 420);
        await require('./account-contract.cjs').freshSlot();
        const code = authenticator.generate(seed);
        const challenge = await shareStore.getAuthInfo();
        await sequelize.query(
          "CREATE TRIGGER reject_otp BEFORE INSERT ON Auths WHEN NEW.type='loginLog' BEGIN SELECT RAISE(ABORT,'fixture'); END",
        );
        try {
          const refused = await request(
            addresses.native,
            '/api/user/two-factor/login',
            'PUT',
            headers,
            JSON.stringify({ ...creds, code }),
          );
          assert.equal(refused.status, 500);
          assert.deepEqual(await shareStore.getAuthInfo(), challenge);
          const [backup] = await sequelize.query(
            "SELECT info FROM Auths WHERE type='authConfig'",
          );
          assert.deepEqual(JSON.parse(backup[0].info), challenge);
        } finally {
          await sequelize.query('DROP TRIGGER reject_otp');
        }
        const result = await submit(addresses.native, code);
        assert.equal(result.code, 200);
        const signed = {
          authorization: 'Bearer ' + result.data.token,
          'user-agent': 'X11',
        };
        assert.equal(
          (await request(addresses.native, who, 'GET', signed)).status,
          200,
        );
        const before = await shareStore.getAuthInfo();
        native.kill('SIGKILL');
        const [, signal] = await nativeExit;
        assert.equal(signal, 'SIGKILL');
        const restarted = spawn(
          binary,
          ['--http', path.join(dir, 'db/database.sqlite'), '0'],
          {
            stdio: ['ignore', 'pipe', 'inherit'],
          },
        );
        const exited = once(restarted, 'exit');
        t.after(async () => {
          if (restarted.exitCode === null && !restarted.signalCode)
            restarted.kill('SIGTERM');
          await exited;
        });
        const lines = readline.createInterface({ input: restarted.stdout });
        const [address] = await Promise.race([
          once(lines, 'line'),
          exited.then(() => {
            throw Error('native restart failed');
          }),
        ]);
        const port = Number(address.split(':')[1]);
        assert.equal((await request(port, who, 'GET', signed)).status, 200);
        assert.deepEqual(await shareStore.getAuthInfo(), before);
        assert.equal((await submit(port, code)).code, 450);
        assert.equal((await submit(port)).code, 420);
        assert.equal((await submit(port, code)).code, 430);
        const after = await shareStore.getAuthInfo();
        assert.equal(after.lastTwoFactorStep, before.lastTwoFactorStep);
        assert.equal(after.tokens.desktop.length, 1);
        assert.equal(
          (await request(port, '/api/user/login-log', 'GET', signed)).status,
          200,
        );
        restarted.kill('SIGTERM');
        await exited;
        reference = await require('./reference-panel.cjs')(referenceRoot);
        assert.equal(
          (await request(reference.port, who, 'GET', signed)).status,
          200,
        );
        const logout = await request(
          reference.port,
          '/api/user/logout',
          'POST',
          signed,
        );
        assert.equal(JSON.parse(logout.body).code, 200);
        assert.equal(
          (await request(reference.port, who, 'GET', signed)).status,
          401,
        );
      },
    );

    if (process.env.QL_PANEL_ROUTE_OBSERVATIONS) {
      assert.ok(
        process.env.QL_PANEL_BASELINE_ROOT,
        'An independent develop checkout is required',
      );
      const rows = registered.map(({ module, method, path }) => {
        const key = method + ' ' + path;
        return {
          module,
          method,
          path,
          hybridDenialMatched: denials.has(key),
          nativeStatuses: [...(observations.get(key) || [])].sort(),
          nativeBusinessSuccess: nativeSuccess.has(key),
          nativeDenialMatched: nativeDenials.has(key),
        };
      });
      await fs.writeFile(
        process.env.QL_PANEL_ROUTE_OBSERVATIONS,
        JSON.stringify(rows),
      );
    }
  },
);
