const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const fsp = require('node:fs/promises');
const os = require('node:os');
const path = require('node:path');
const express = require('express');
const rateLimit = require('express-rate-limit');
const { frontendStatic } = require('../../back/shared/frontendStatic');

test('API namespaces skip frontend filesystem lookups without bypassing auth or breaking uploads and base paths', async (t) => {
  const root = await fsp.mkdtemp(path.join(os.tmpdir(), 'ql-frontend-static-'));
  t.after(() => fsp.rm(root, { recursive: true, force: true }));
  const dist = path.join(root, 'dist');
  const upload = path.join(root, 'upload');
  for (const directory of [
    dist,
    upload,
    path.join(dist, 'api'),
    path.join(dist, 'apiary'),
  ])
    await fsp.mkdir(directory, { recursive: true });
  await fsp.writeFile(path.join(dist, 'index.html'), 'SPA');
  await fsp.writeFile(path.join(dist, 'asset.js'), 'console.log(1)');
  await fsp.writeFile(path.join(dist, 'api/secret'), 'must not be served');
  await fsp.writeFile(path.join(dist, 'apiary/example'), 'sibling');
  await fsp.writeFile(path.join(upload, 'public.txt'), 'UPLOAD');
  const router = express.Router();
  router.use(rateLimit({ windowMs: 60_000, limit: 100 }));
  router.use('/api/static', express.static(upload));
  router.use(frontendStatic(dist, ['/api', '/open']));
  router.use(['/api', '/open'], (_req, res) =>
    res.status(401).json({ code: 401 }),
  );
  router.get('*', (_req, res) => res.sendFile(path.join(dist, 'index.html')));
  const app = express();
  app.use('/panel', router);
  app.use(router);
  const server = await new Promise((resolve) => {
    const server = app.listen(0, '127.0.0.1', () => resolve(server));
  });
  t.after(() => {
    server.closeAllConnections();
    return new Promise((resolve) => server.close(resolve));
  });
  const url = `http://127.0.0.1:${server.address().port}`;
  const stat = fs.stat;
  let frontendLookups = 0;
  t.mock.method(fs, 'stat', function (file, ...args) {
    if (String(file).startsWith(dist)) frontendLookups++;
    return stat.call(this, file, ...args);
  });
  for (const base of ['', '/panel']) {
    for (const route of [
      '/api',
      '/api/secret?download=1',
      '/api/dashboard/overview',
      '/open',
      '/open/logs',
    ]) {
      const before = frontendLookups;
      const response = await fetch(url + base + route);
      assert.equal(response.status, 401, route);
      assert.deepEqual(await response.json(), { code: 401 });
      assert.equal(frontendLookups, before, route);
    }
    assert.equal(
      await (await fetch(url + base + '/api/static/public.txt')).text(),
      'UPLOAD',
    );
    assert.equal(
      await (await fetch(url + base + '/apiary/example')).text(),
      'sibling',
    );
    assert.equal(
      await (await fetch(url + base + '/scripts/editor')).text(),
      'SPA',
    );
    const asset = await fetch(url + base + '/asset.js');
    assert.equal(await asset.text(), 'console.log(1)');
    const head = await fetch(url + base + '/asset.js', { method: 'HEAD' });
    assert.equal(await head.text(), '');
    assert.equal(head.headers.get('content-length'), '14');
    const range = await fetch(url + base + '/asset.js', {
      headers: { Range: 'bytes=0-2' },
    });
    assert.equal(range.status, 206);
    assert.equal(await range.text(), 'con');
    const unchanged = await fetch(url + base + '/asset.js', {
      headers: {
        'If-None-Match': asset.headers.get('etag'),
        'Cache-Control': 'max-age=0',
      },
    });
    assert.equal(unchanged.status, 304);
  }
  assert.ok(
    frontendLookups > 0,
    'normal frontend paths still use express.static',
  );
});
