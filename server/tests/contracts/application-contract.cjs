const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const path = require('node:path');
const { once } = require('node:events');
const { execFile, spawn } = require('node:child_process');
const { promisify } = require('node:util');
const { setTimeout: delay } = require('node:timers/promises');

module.exports = async (
  t,
  {
    addresses: { node, native },
    auth,
    token,
    save,
    request,
    dir,
    binary,
    nativeResponses,
    reference,
    setLang,
  },
) => {
  const { AppModel } = require('../../../back/data/open');
  const { shareStore } = require('../../../back/shared/store');
  const { sequelize } = require('../../../back/data');
  const { default: OpenService } = require('../../../back/services/open');
  const service = new OpenService(console);
  const config = path.join(dir, 'config');
  const marker = path.join(config, '.apps-state.lock');
  const file = path.join(config, 'token.json');
  const database = path.join(dir, 'db', 'database.sqlite');
  const command = async (...args) => {
    const { stdout } = await promisify(execFile)(
      binary,
      [args[0], database, ...args.slice(1)],
      { timeout: 20000 },
    );
    return stdout.trim();
  };
  const init = () => command('--init-apps');
  const acquire = (renew = false) =>
    command('--system-token', ...(renew ? ['--renew'] : []));
  const apps = '/api/apps';
  const list = async () =>
    JSON.parse(
      JSON.stringify(await AppModel.findAll({ order: [['id', 'ASC']] })),
    );
  const row = async (id) => (await list()).find((x) => x.id === id);
  const system = async () => (await list()).find((x) => x.name === 'system');
  const synced = async () =>
    assert.deepEqual(await shareStore.getApps(), await list());
  const send = (port, method, url, payload, headers = auth) =>
    request(
      port,
      url,
      method,
      { 'content-type': 'application/json', ...headers },
      JSON.stringify(payload),
    );
  const exchange = (port, app, route = '/open/auth/token', headers = {}) =>
    request(
      port,
      route +
        '?' +
        new URLSearchParams({
          client_id: app.client_id,
          client_secret: app.client_secret,
        }),
      'GET',
      headers,
    );
  const uuid =
    /^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/;
  const key = (s, n) => {
    assert.equal(s.length, n);
    for (const re of [/^[0-9A-Za-z_-]+$/, /[A-Z]/, /[a-z]/, /\d/, /[_-]/])
      assert.match(s, re);
  };
  const valid = (res) => {
    assert.equal(res.status, 200);
    const parsed = JSON.parse(res.body);
    assert.equal(parsed.code, 200);
    return parsed.data;
  };
  const checkAccess = async (value, status, url = '/open/crons/views') => {
    const headers = { authorization: 'Bearer ' + value };
    const original = await request(node, url, 'GET', headers);
    assert.equal(original.status, status);
    assert.deepEqual(await request(native, url, 'GET', headers), original);
  };
  const confirm = (port, name, res) => {
    if (port === native) nativeResponses.confirm(name, res);
  };
  const empty = async () => {
    await AppModel.destroy({ where: {} });
    await shareStore.updateApps([]);
    await save({ token });
  };
  await fs.mkdir(config, { recursive: true });
  try {
    await t.test(
      'application validation, query errors, absent rows and protected issuance match develop',
      async () => {
        await empty();
        for (const [method, url, data, expected] of [
          ['POST', apps, { name: 'system' }, 400],
          ['POST', apps, { name: 2 }, 400],
          ['POST', apps, { scopes: [] }, 400],
          ['POST', apps, { scopes: ['apps'] }, 400],
          ['POST', apps, { scopes: ['crons', false] }, 400],
          ['POST', apps, { scopes: [''] }, 400],
          ['POST', apps, { scopes: 'crons' }, 400],
          ['PUT', apps, { id: 1, scopes: ['apps'] }, 400],
          ['PUT', apps, { name: 'missing' }, 400],
          ['PUT', apps, { id: 1, extra: 0 }, 400],
          ['PUT', apps, { id: 'bad' }, 400],
          ['PUT', apps, { id: 999999 }, 200],
          ['PUT', apps + '/bad/reset-secret', undefined, 400],
          ['PUT', apps + '/999999/reset-secret', undefined, 200],
          ['DELETE', apps, {}, 400],
          ['DELETE', apps, [], 400],
          ['DELETE', apps, ['bad'], 400],
          ['DELETE', apps, [999999], 200],
        ]) {
          const original = await send(node, method, url, data);
          assert.equal(original.status, expected);
          assert.deepEqual(
            await send(native, method, url, data),
            original,
            method + ' ' + url,
          );
        }
        for (const lang of ['en', 'zh']) {
          await setLang(lang);
          await reference.language(lang);
          for (const url of [
            '/api/auth/token',
            '/open/auth/token',
            '/open/auth/token?client_id=',
            '/open/auth/token?client_id=x',
            '/open/auth/token?client_id=x&client_id=y',
            '/open/auth/token?client_id=x&client_secret=y&extra=1',
            '/open/auth/token?client_id=x&client_secret=y',
          ]) {
            const original = await request(node, url, 'GET');
            assert.equal(
              original.status,
              url.startsWith('/api/')
                ? 401
                : url.endsWith('secret=y')
                ? 200
                : 400,
            );
            assert.deepEqual(await request(native, url, 'GET'), original);
          }
        }
        assert.deepEqual(await list(), []);
      },
    );
    await t.test(
      'app CRUD, live scopes, token reuse and secret reset interoperate across listeners',
      async () => {
        const shapes = [];
        for (const [port, other] of [
          [node, native],
          [native, node],
        ]) {
          await empty();
          const payload = { name: ':跨版本', scopes: ['crons:read'] };
          const create = await send(port, 'POST', apps, payload);
          const app = valid(create);
          key(app.client_id, 12);
          key(app.client_secret, 24);
          const created = await row(app.id);
          assert.deepEqual(app, { ...created, tokens: [] });
          assert.equal(created.name, payload.name);
          await synced();
          confirm(port, 'POST ' + apps, create);
          const duplicate = await send(port, 'POST', apps, payload);
          assert.equal(duplicate.status, 409);
          assert.deepEqual(duplicate, await send(other, 'POST', apps, payload));
          const issued = [];
          for (let i = 0; i < 6; i++) {
            const protectedRoute = i === 0;
            const route = protectedRoute
              ? '/api/auth/token'
              : i === 1
              ? '/panel/open/auth/token'
              : '/open/auth/token';
            const res = await exchange(
              port,
              app,
              route,
              protectedRoute ? auth : {},
            );
            const value = valid(res);
            assert.equal(value.token_type, 'Bearer');
            assert.match(value.token, uuid);
            assert.ok(
              Math.abs(
                value.expiration - Math.round(Date.now() / 1000) - 2592000,
              ) < 5,
            );
            issued.push(value.token);
            const tokens = (await row(app.id)).tokens;
            assert.deepEqual(
              tokens.map((x) => x.value),
              issued.slice(0, 5),
            );
            assert.equal(tokens.at(-1).expiration, value.expiration);
            await synced();
            if (protectedRoute) confirm(port, 'GET /api/auth/token', res);
          }
          assert.equal(new Set(issued).size, 5);
          assert.equal(issued[4], issued[5]);
          await checkAccess(issued[0], 200);
          await checkAccess(issued[0], 401, apps);
          await checkAccess(issued[0], 401, '/open/apps');
          const update = await send(port, 'PUT', apps, {
            id: String(app.id),
            name: 'read',
            scopes: ['logs:read'],
          });
          const changed = valid(update);
          assert.deepEqual(changed, { ...(await row(app.id)), tokens: [] });
          assert.equal(changed.client_secret, app.client_secret);
          assert.equal((await row(app.id)).tokens.length, 5);
          await synced();
          await checkAccess(issued[0], 401);
          confirm(port, 'PUT ' + apps, update);
          assert.deepEqual(
            await request(native, '/open/apps', 'GET', auth),
            await request(node, '/open/apps', 'GET', auth),
          );
          const form = new URLSearchParams({
            id: String(app.id),
            'scopes[]': 'crons:read',
          });
          const formRes = await request(
            port,
            '/panel/api/apps/',
            'PUT',
            { ...auth, 'content-type': 'application/x-www-form-urlencoded' },
            String(form),
          );
          assert.deepEqual(valid(formRes).scopes, ['crons:read']);
          await checkAccess(issued[0], 200);
          const reset = await send(
            port,
            'PUT',
            apps + '/' + app.id + '/reset-secret',
          );
          const rotated = valid(reset);
          assert.equal(rotated.client_id, app.client_id);
          assert.notEqual(rotated.client_secret, app.client_secret);
          key(rotated.client_secret, 24);
          assert.deepEqual(rotated, await row(app.id));
          assert.deepEqual(rotated.tokens, []);
          await synced();
          await checkAccess(issued[0], 401);
          assert.equal(JSON.parse((await exchange(other, app)).body).code, 400);
          confirm(port, 'PUT /api/apps/:id/reset-secret', reset);
          const fresh = valid(await exchange(other, rotated));
          await checkAccess(fresh.token, 200);
          const remove = await send(port, 'DELETE', apps, [app.id]);
          assert.deepEqual(JSON.parse(remove.body), { code: 200 });
          assert.deepEqual(await list(), []);
          await synced();
          await checkAccess(fresh.token, 401);
          confirm(port, 'DELETE ' + apps, remove);
          shapes.push([app, changed, rotated].map(Object.keys));
        }
        assert.deepEqual(shapes[1], shapes[0]);
      },
    );
    await t.test(
      'system app initialization preserves credentials and protects mixed batches',
      async () => {
        await empty();
        assert.equal(await init(), '');
        const original = await system();
        assert.deepEqual(original.scopes, ['crons', 'system', 'dashboard']);
        const first = await acquire();
        assert.match(first, uuid);
        const old = await system();
        await AppModel.update(
          { scopes: ['crons', 'system'] },
          { where: { id: original.id } },
        );
        await init();
        const upgraded = await system();
        assert.deepEqual(upgraded.tokens, old.tokens);
        assert.equal(upgraded.client_secret, old.client_secret);
        assert.deepEqual(upgraded.scopes, original.scopes);
        await synced();
        await checkAccess(first, 200, '/open/system/notify-log');
        const app = valid(
          await send(native, 'POST', apps, { name: 'keep', scopes: ['crons'] }),
        );
        const before = await list();
        for (const [method, url, data] of [
          ['PUT', apps, { id: old.id, name: 'renamed' }],
          ['PUT', apps, { id: app.id, name: 'system' }],
          ['PUT', apps + '/' + old.id + '/reset-secret'],
          ['DELETE', apps, [app.id, old.id]],
        ]) {
          const original = await send(node, method, url, data);
          assert.equal(original.status, 403);
          assert.deepEqual(await send(native, method, url, data), original);
          assert.deepEqual(await list(), before);
          await synced();
        }
        const projected = valid(await request(native, apps, 'GET', auth));
        assert.deepEqual(
          projected.map((x) => x.name),
          ['keep'],
        );
      },
    );
    await t.test(
      'Node and Rust publish one token under a shared lock and repair missing cache and files',
      async () => {
        await empty();
        await init();
        const results = await Promise.all([
          acquire(),
          service.generateSystemToken().then((x) => x.value),
          acquire(),
          acquire(),
        ]);
        assert.equal(new Set(results).size, 1);
        const first = results[0];
        const readFile = async () =>
          JSON.parse(await fs.readFile(file, 'utf8'));
        assert.equal((await readFile()).value, first);
        assert.equal((await fs.stat(file)).mode & 0o777, 0o600);
        await fs.chmod(file, 0o640);
        await shareStore.updateApps([]);
        assert.equal(await acquire(), first);
        await synced();
        const renew = await acquire(true);
        assert.notEqual(renew, first);
        assert.equal((await readFile()).value, renew);
        assert.equal((await fs.stat(file)).mode & 0o777, 0o640);
        await checkAccess(renew, 200);
        await fs.unlink(file);
        await fs.mkdir(file);
        await assert.rejects(acquire(true));
        const committed = await system();
        assert.equal(committed.tokens.length, 3);
        await synced();
        await fs.rmdir(file);
        const recovered = await acquire();
        assert.equal((await readFile()).value, recovered);
        assert.ok(committed.tokens.some((x) => x.value === recovered));
        assert.equal((await system()).tokens.length, 3);
        await assert.rejects(fs.stat(marker), { code: 'ENOENT' });
      },
    );
    await t.test(
      'cache rejection rolls back secret reset and delayed requests recheck live sessions',
      async () => {
        await empty();
        const app = valid(
          await send(native, 'POST', apps, {
            name: 'rollback',
            scopes: ['crons'],
          }),
        );
        const issued = valid(await exchange(native, app));
        const before = await list();
        await sequelize.query(
          "ATTACH DATABASE '" +
            path.join(dir, 'db/keyv.sqlite').replaceAll("'", "''") +
            "' AS appcache",
        );
        try {
          await sequelize.query(
            "CREATE TRIGGER appcache.reject_app BEFORE UPDATE OF value ON keyv WHEN NEW.key='keyv:apps' BEGIN SELECT RAISE(ABORT,'fixture'); END",
          );
          try {
            assert.equal(
              (await send(native, 'PUT', apps + '/' + app.id + '/reset-secret'))
                .status,
              500,
            );
            assert.deepEqual(await list(), before);
            await synced();
            await checkAccess(issued.token, 200);
          } finally {
            await sequelize.query('DROP TRIGGER appcache.reject_app');
          }
        } finally {
          await sequelize.query('DETACH DATABASE appcache');
        }
        const release = await require('proper-lockfile').lock(
          path.join(config, '.apps-state'),
          { realpath: false, stale: 10000 },
        );
        const pending = send(native, 'DELETE', apps, [app.id]);
        try {
          await delay(200);
          assert.deepEqual(await list(), before);
          await save({});
        } finally {
          await release();
        }
        assert.equal((await pending).status, 401);
        assert.deepEqual(await list(), before);
        await save({ token });
        await fs.mkdir(marker);
        const old = new Date(Date.now() - 20000);
        await fs.utimes(marker, old, old);
        valid(await send(native, 'DELETE', apps, [app.id]));
        await assert.rejects(fs.stat(marker), { code: 'ENOENT' });
        await synced();
      },
    );
    await t.test(
      'concurrent HTTP issuers preserve all live credentials and discard expired entries',
      async () => {
        await empty();
        const app = valid(
          await send(node, 'POST', apps, {
            name: 'race',
            scopes: ['crons:read'],
          }),
        );
        const expired = { value: 'expired', expiration: 1 };
        await AppModel.update({ tokens: [expired] }, { where: { id: app.id } });
        const results = await Promise.all(
          [node, native, node, native].map((port) => exchange(port, app)),
        );
        const issued = results.map((res) => valid(res).token);
        assert.equal(new Set(issued).size, 4);
        assert.deepEqual(
          (await row(app.id)).tokens.map((x) => x.value).sort(),
          issued.sort(),
        );
        await synced();
        for (const value of issued) await checkAccess(value, 200);
        await checkAccess(expired.value, 401);
        for (const headers of [{}, auth]) {
          const url = '/open/auth/token/?client_id=bad&client_secret=bad';
          const original = await request(node, url, 'GET', headers);
          assert.equal(original.status, headers === auth ? 200 : 401);
          assert.deepEqual(
            await request(native, url, 'GET', headers),
            original,
          );
        }
      },
    );
    await t.test(
      'SIGKILL during a blocked renewal leaves no partial state and the next Rust process reclaims the lease',
      async () => {
        await empty();
        await init();
        const current = await acquire();
        const fileBefore = await fs.readFile(file, 'utf8');
        const before = await list();
        // Hold SQLite so the child must wait with the shared apps lock held.
        await sequelize.transaction(async (transaction) => {
          await sequelize.query(
            "UPDATE Apps SET name=name WHERE name='system'",
            { transaction },
          );
          const worker = spawn(
            binary,
            ['--system-token', database, '--renew'],
            { stdio: 'ignore' },
          );
          const exited = once(worker, 'exit');
          try {
            let start;
            for (let i = 0; i < 200; i++) {
              start = await fs.stat(marker).catch((e) => {
                if (e.code !== 'ENOENT') throw e;
              });
              if (start) break;
              await delay(10);
            }
            assert.ok(start);
            await delay(3400);
            assert.ok((await fs.stat(marker)).mtimeMs > start.mtimeMs);
          } finally {
            worker.kill('SIGKILL');
            assert.equal((await exited)[1], 'SIGKILL');
          }
        });
        assert.deepEqual(await list(), before);
        assert.equal(await fs.readFile(file, 'utf8'), fileBefore);
        await synced();
        assert.equal(await acquire(), current);
        await assert.rejects(fs.stat(marker), { code: 'ENOENT' });
        assert.deepEqual(await list(), before);
        await synced();
      },
    );
    await t.test(
      'open and protected aliases share a 100 request budget without consuming the login limit',
      async () => {
        const source = { 'x-forwarded-for': '192.0.2.215' };
        for (let i = 0; i <= 100; i++) {
          const url = [
            '/open/auth/token',
            '/api/auth/token',
            '/open/auth/token/',
          ][i % 3];
          const headers = i % 3 ? { ...auth, ...source } : source;
          const expected = await request(node, url, 'GET', headers);
          assert.equal(expected.status, i === 100 ? 429 : 400);
          assert.deepEqual(
            await request(native, url, 'GET', headers),
            expected,
          );
        }
        assert.equal(
          (await send(native, 'POST', '/api/user/login', {}, source)).status,
          400,
        );
      },
    );
  } finally {
    await empty();
    await setLang('zh');
    await reference.language('zh');
  }
};
