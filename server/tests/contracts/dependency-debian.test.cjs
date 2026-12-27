// A disposable Debian container only. This test installs one inert file from
// a local file: source using the image's own dpkg and apt, never a host volume.
const test = require('node:test');
const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const { setTimeout: sleep } = require('node:timers/promises');

test(
  'offline Debian package installation and removal with both panels',
  { timeout: 130000 },
  async (t) => {
    assert.equal(process.env.QL_OFFLINE_PACKAGE_TEST, '1');
    assert.ok(fs.existsSync('/.dockerenv'));
    assert.equal(process.getuid(), 0);
    const name = 'ql-offline-linux-fixture';
    const target = '/usr/share/' + name + '/test.txt';
    assert.equal(fs.existsSync(target), false);
    const tmp = fs.mkdtempSync('/tmp/ql-apt-');
    t.after(() => fs.rmSync(tmp, { recursive: true, force: true }));
    fs.chmodSync(tmp, 0o755);
    const control = [
      'Package: ' + name,
      'Version: 1.0',
      'Architecture: all',
      'Maintainer: Test <test@example.invalid>',
      'Description: Disposable file for panel tests',
      '',
    ].join('\n');
    fs.mkdirSync(path.join(tmp, 'pkg/DEBIAN'), { recursive: true });
    fs.mkdirSync(path.join(tmp, 'pkg', path.dirname(target)), {
      recursive: true,
    });
    fs.writeFileSync(path.join(tmp, 'pkg/DEBIAN/control'), control);
    fs.writeFileSync(path.join(tmp, 'pkg', target), 'dependency data');
    execFileSync('dpkg-deb', ['--build', 'pkg', 'fixture.deb'], { cwd: tmp });
    const bytes = fs.readFileSync(path.join(tmp, 'fixture.deb'));
    fs.writeFileSync(
      path.join(tmp, 'Packages'),
      control +
        'Filename: ./fixture.deb\nSize: ' +
        bytes.length +
        '\nSHA256: ' +
        crypto.createHash('sha256').update(bytes).digest('hex') +
        '\n\n',
    );
    fs.writeFileSync(
      path.join(tmp, 'sources.list'),
      'deb [trusted=yes] file:' + tmp + ' ./\n',
    );
    fs.mkdirSync(path.join(tmp, 'lists/partial'), { recursive: true });
    const conf = path.join(tmp, 'apt.conf');
    fs.writeFileSync(
      conf,
      [
        'Dir::Etc::sourcelist "' + tmp + '/sources.list";',
        'Dir::Etc::sourceparts "-";',
        'Dir::State::lists "' + tmp + '/lists";',
        'Acquire::Languages "none";',
      ].join('\n'),
    );
    // Already root. sudo would strip APT_CONFIG, selecting the regular sources.
    Object.assign(process.env, {
      QL_CONTAINER: 'false',
      APT_CONFIG: conf,
      DEBIAN_FRONTEND: 'noninteractive',
    });
    execFileSync('apt-get', ['update'], { cwd: tmp });
    const { node, rust, call, token, db } =
      await require('./standalone-fixture.cjs')(t);
    for (const addr of [node, rust]) {
      const create = await call(
        addr,
        '/api/dependencies',
        'POST',
        [{ type: 2, name }],
        token,
      );
      assert.equal(create.status, 200);
      const id = create.body.data[0].id;
      const row = () =>
        db.prepare('SELECT status,log FROM Dependences WHERE id=?').get(id);
      for (let i = 0; i < 350 && [0, 6].includes(row()?.status); i++)
        await sleep(80);
      assert.equal(row()?.status, 1, row()?.log.slice(-600));
      assert.equal(fs.readFileSync(target, 'utf8'), 'dependency data');
      assert.equal(
        execFileSync('dpkg-query', ['-W', '-f=${Status}', name], {
          encoding: 'utf8',
        }),
        'install ok installed',
      );
      const del = await call(addr, '/api/dependencies', 'DELETE', [id], token);
      assert.equal(del.status, 200);
      for (let i = 0; i < 350 && ![undefined, 5].includes(row()?.status); i++)
        await sleep(80);
      assert.equal(row(), undefined, row()?.log.slice(-600));
      assert.equal(fs.existsSync(target), false);
    }
  },
);
