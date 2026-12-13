// A local tarball and loopback registry exercise the image's actual pnpm.
// Run only inside a disposable, network-disabled dev container.
const assert = require('node:assert/strict');
const test = require('node:test');
const { execFileSync } = require('node:child_process');
const { once } = require('node:events');
const crypto = require('node:crypto');
const http = require('node:http');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { setTimeout: sleep } = require('node:timers/promises');

test(
  'real pnpm install, force reinstall, refresh and uninstall on a loopback registry',
  { timeout: 135000 },
  async (t) => {
    assert.equal(process.env.QL_OFFLINE_PACKAGE_TEST, '1');
    const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'panel-pnpm-'));
    t.after(() => fs.rmSync(tmp, { recursive: true, force: true }));
    const name = 'ql-offline-fixture';
    const version = '1.0.0';
    fs.mkdirSync(path.join(tmp, 'package'));
    fs.writeFileSync(
      path.join(tmp, 'package', 'package.json'),
      JSON.stringify({ name, version, main: 'index.js' }),
    );
    fs.writeFileSync(
      path.join(tmp, 'package', 'index.js'),
      'module.exports = 3145;',
    );
    const bytes = execFileSync('tar', ['czf', '-', 'package'], { cwd: tmp });
    let registry,
      hits = 0;
    const server = http.createServer((req, res) => {
      if (req.url === '/fixture.tgz') {
        hits++;
        res.end(bytes);
        return;
      }
      if (req.url !== '/' + name) {
        res.writeHead(404).end();
        return;
      }
      const dist = {
        tarball: registry + 'fixture.tgz',
        shasum: crypto.createHash('sha1').update(bytes).digest('hex'),
      };
      res.setHeader('content-type', 'application/json');
      res.end(
        JSON.stringify({
          name,
          'dist-tags': { latest: version },
          versions: { [version]: { name, version, dist } },
        }),
      );
    });
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    t.after(() => server.close());
    registry = 'http://127.0.0.1:' + server.address().port + '/';
    const home = path.join(tmp, 'bin');
    const globalDir = path.join(tmp, 'global');
    fs.mkdirSync(home);
    Object.assign(process.env, {
      PNPM_HOME: home,
      PATH: home + ':' + process.env.PATH,
      npm_config_registry: registry,
      npm_config_fetch_retries: '0',
      npm_config_global_bin_dir: home,
      npm_config_global_dir: globalDir,
      npm_config_store_dir: path.join(tmp, 'store'),
      npm_config_ignore_scripts: 'true',
      NO_PROXY: '127.0.0.1',
      no_proxy: '127.0.0.1',
    });
    const { db, node, rust, token, call } =
      await require('./standalone-fixture.cjs')(t);
    function installed() {
      const files = fs.readdirSync(globalDir, { recursive: true });
      return files.some(
        (f) =>
          f.endsWith('/node_modules/' + name) &&
          fs.existsSync(path.join(globalDir, f, 'index.js')) &&
          fs.readFileSync(path.join(globalDir, f, 'index.js'), 'utf8') ===
            'module.exports = 3145;' &&
          !f.includes('.pnpm/'),
      );
    }
    for (const addr of [node, rust]) {
      const api = async (method, tail, body) => {
        const r = await call(
          addr,
          '/api/dependencies' + tail,
          method,
          body,
          token,
        );
        assert.equal(r.status, 200);
        assert.equal(r.body.code, 200);
        return r.body.data;
      };
      const id = (await api('POST', '', [{ name, type: 0 }]))[0].id;
      const row = () =>
        db.prepare('SELECT status,log FROM Dependences WHERE id=?').get(id);
      const wait = async (check, label) => {
        for (let i = 0; i < 300; i++) {
          if (await check()) return;
          await sleep(80);
        }
        assert.fail(label + ' ' + row()?.log.slice(-500));
      };
      for (const stage of ['install', 'reinstall']) {
        if (stage === 'reinstall')
          assert.equal((await api('PUT', '/reinstall', [id]))[0].status, 6);
        await wait(() => [1, 2].includes(row().status), stage);
        assert.equal(row().status, 1, row().log.slice(-640));
        assert.ok(installed());
      }
      const job = await api('POST', '/refresh', { type: 'nodejs' });
      await wait(
        async () =>
          (await api('GET', '/refresh/' + job.id)).state === 'completed',
        'refresh',
      );
      assert.equal(row().status, 1);
      await api('DELETE', '', [id]);
      await wait(() => [undefined, 5].includes(row()?.status), 'uninstall');
      assert.equal(row(), undefined, row()?.log.slice(-500));
      assert.ok(!installed());
    }
    assert.ok(hits >= 1);
  },
);
