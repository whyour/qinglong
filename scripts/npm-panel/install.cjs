const fs = require('node:fs/promises');
const path = require('node:path');
const { execFileSync } = require('node:child_process');
const assert = require('node:assert/strict');
const {
  runtimeTarget,
  targetKey,
  extractArchive,
  verifyPayload,
  sha256,
} = require('./platformBundle.cjs');
const { restoreEnvironment } = require('./install-package.cjs');
const metadata = require('./package.json');

async function installNative() {
  const target = await runtimeTarget();
  const key = targetKey(target);
  const { platforms, ...pin } = metadata.qinglong;
  if (platforms) {
    if (metadata.private && !process.env.QL_NPM_ARCHIVE) {
      throw new Error('An offline candidate requires QL_NPM_ARCHIVE');
    }
    assert.ok(
      Object.hasOwn(platforms, key),
      'Unsupported Linux platform: ' + key,
    );
    Object.assign(pin, platforms[key], { target: key });
  }
  assert.equal(key, pin.target, 'Wrong npm platform');
  const stage = await fs.mkdtemp(path.join(__dirname, '.install-'));
  try {
    let archive = path.join(__dirname, 'panel.tar.gz');
    if (platforms) {
      archive = process.env.QL_NPM_ARCHIVE || path.join(stage, 'download');
      assert.ok(path.isAbsolute(archive), 'QL_NPM_ARCHIVE must be absolute');
      if (!process.env.QL_NPM_ARCHIVE) {
        execFileSync('curl', [
          '--disable',
          '--fail',
          '--silent',
          '--show-error',
          '--location',
          '--proto',
          '=https',
          '--proto-redir',
          '=https',
          '--connect-timeout',
          '15',
          '--max-time',
          '600',
          '--retry',
          '2',
          '--max-filesize',
          String(pin.size),
          '--output',
          archive,
          pin.url,
        ]);
      }
      const stat = await fs.stat(archive);
      assert.ok(
        stat.isFile() && stat.size === pin.size,
        'Wrong npm archive size',
      );
    }
    assert.equal(
      sha256(await fs.readFile(archive)),
      pin.sha256,
      'Corrupt upgrade archive',
    );
    await extractArchive(archive, stage);
    const incoming = path.join(stage, 'qinglong');
    const source = path.join(incoming, 'source');
    const assets = path.join(incoming, 'static');
    const read = async (file) => JSON.parse(await fs.readFile(file, 'utf8'));
    const manifest = await read(path.join(incoming, 'bundle.json'));
    assert.equal(manifest.panel, 'rust');
    assert.equal(manifest.sourceCommit, pin.sourceCommit);
    assert.equal(manifest.version, pin.version);
    await verifyPayload({ source, static: assets }, manifest, target);
    const build = await read(path.join(assets, 'build-info.json'));
    assert.equal(build.dirty, false);
    assert.equal(build.panel, 'rust');
    assert.equal(build.sourceCommit, pin.sourceCommit);
    assert.equal(build.lockfileSha256, manifest.lockfileSha256);
    const binary = 'build/qinglong-runtime-shadow';
    assert.equal(build.files[binary], pin.backendSha256);
    assert.equal(
      sha256(await fs.readFile(path.join(assets, binary))),
      pin.backendSha256,
    );
    const probe = JSON.parse(
      execFileSync(path.join(assets, binary), ['--upgrade-probe'], {
        timeout: 30000,
      }),
    );
    assert.deepEqual(probe, {
      format: 1,
      target: pin.target,
      sourceCommit: pin.sourceCommit,
      sqlite: 42,
      slot: 2208988860000,
    });
    await fs.rename(assets, path.join(source, 'static'));
    // environment.cjs reads the package .env. Release slots must not link outside runtime.
    await fs.mkdir(path.join(source, 'bin'));
    await fs.symlink('../shell/task.sh', path.join(source, 'bin/task'));
    await fs.symlink('../shell/update.sh', path.join(source, 'bin/ql'));
    // npm rebuild must never overwrite a live installation or its active slot.
    const destination = path.join(__dirname, 'runtime');
    try {
      await fs.rename(source, destination);
    } catch (error) {
      if (!['ENOTEMPTY', 'EEXIST'].includes(error.code)) throw error;
      assert.equal(
        sha256(await fs.readFile(path.join(destination, 'static', binary))),
        pin.backendSha256,
      );
      const legacy = path.join(destination, '.env');
      const target = await fs.readlink(legacy).catch((err) => {
        if (!['ENOENT', 'EINVAL'].includes(err.code)) throw err;
      });
      if (target === '../.env') await fs.unlink(legacy);
    }
    if (platforms) {
      // Preserve the platform map for rebuilds and expose the selected pin to
      // the offline switch tool only after the executable passed its probe.
      const file = path.join(stage, 'package.json');
      await fs.writeFile(
        file,
        JSON.stringify(
          { ...metadata, qinglong: { ...pin, platforms } },
          null,
          2,
        ) + '\n',
      );
      await fs.rename(file, path.join(__dirname, 'package.json'));
    }
    restoreEnvironment(__dirname);
  } finally {
    await fs.rm(stage, { recursive: true, force: true });
  }
}
installNative().catch((error) => {
  console.error(error.message);
  process.exitCode = 1;
});
