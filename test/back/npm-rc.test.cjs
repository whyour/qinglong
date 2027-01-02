const assert = require('node:assert/strict');
const { execFileSync, spawnSync } = require('node:child_process');
const { createHash } = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');

test('multi-platform npm candidates remain private and require an offline archive', (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ql-pack-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const write = (file, data) => {
    const dest = path.join(root, file);
    fs.mkdirSync(path.dirname(dest), { recursive: true });
    fs.writeFileSync(
      dest,
      typeof data === 'string' ? data : JSON.stringify(data),
    );
  };
  for (const file of [
    'scripts/npm-panel/pack.cjs',
    'scripts/npm-panel/install.cjs',
    'scripts/npm-panel/download.cjs',
  ])
    write(file, fs.readFileSync(file, 'utf8'));
  for (const file of [
    'README-NODE.md',
    'LICENSE',
    '.env.example',
    'shell/install-package.cjs',
    'server/tools/legacy-node-entry.py',
    'scripts/npm-panel/switch.py',
    'scripts/npm-panel/launch.sh',
    'scripts/npm-panel/environment.cjs',
  ])
    write(file, '');
  write(
    'cli/dist/internal/maintenance/platformBundle.cjs',
    "exports.runtimeTarget = () => ({}); exports.targetKey = () => 'linux-x64-glibc';",
  );
  const name = 'x64-glibc';
  write('deploy/docker/targets.json', { include: [{ name }] });
  const target = 'linux-' + name;
  const sourceCommit = 'a'.repeat(40);
  const filename = 'qinglong-' + sourceCommit + '-' + target + '.tar.gz';
  const sha256 = createHash('sha256').update('fixture').digest('hex');
  const rustUpgrade = {
    format: 1,
    target,
    sourceCommit,
    backendSha256: 'b'.repeat(64),
  };
  write(filename, 'fixture');
  const pack = (
    version,
    ref = 'refs/heads/master',
    event = 'push',
    repo = 'whyour/qinglong',
  ) => {
    const url =
      'https://github.com/whyour/qinglong/releases/download/upgrade-rust-v' +
      version +
      '/' +
      filename.replace('.tar.gz', '-123-1.tar.gz');
    write('package.json', { version });
    write(filename + '.json', {
      version,
      filename,
      sourceCommit,
      format: 2,
      target,
      sha256,
      size: 7,
      rustUpgrade,
    });
    write('index.json', {
      channel: 'master',
      version,
      sourceCommit,
      buildId: '123-1',
      packages: { [target]: { url, sha256, size: 7, rustUpgrade } },
    });
    return spawnSync(
      process.execPath,
      ['scripts/npm-panel/pack.cjs', filename, sha256, 'out', 'index.json'],
      {
        cwd: root,
        encoding: 'utf8',
        env: {
          ...process.env,
          GITHUB_REF: ref,
          GITHUB_EVENT_NAME: event,
          GITHUB_REPOSITORY: repo,
        },
      },
    );
  };
  for (const [isPrivate, ...args] of [
    [true, '3.0.0-rc.0'],
    [true, '3.0.0', 'refs/heads/develop'],
    [true, '3.0.0', 'refs/heads/master', 'workflow_dispatch'],
    [true, '3.0.0', 'refs/heads/master', 'push', 'fork/qinglong'],
    [false, '3.0.0'],
  ]) {
    const [version] = args;
    const result = pack(...args);
    assert.equal(result.status, 0, result.stderr);
    execFileSync('tar', ['-xzf', result.stdout.trim()], { cwd: root });
    const manifest = JSON.parse(
      fs.readFileSync(path.join(root, 'package/package.json')),
    );
    assert.equal(manifest.version, version);
    assert.equal(!!manifest.private, isPrivate);
    if (manifest.private) {
      const install = spawnSync(process.execPath, ['package/install.cjs'], {
        cwd: root,
        encoding: 'utf8',
        env: { ...process.env, QL_NPM_ARCHIVE: '' },
      });
      assert.equal(install.status, 1);
      assert.match(install.stderr, /requires QL_NPM_ARCHIVE/);
    }
  }
  for (const version of ['3.0.0-rc.01', '3.0.0-beta.1'])
    assert.notEqual(pack(version).status, 0);
});
