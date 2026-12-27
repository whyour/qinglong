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
const { qinglong: pin } = require('./package.json');

async function installNative() {
  const archive = path.join(__dirname, 'panel.tar.gz');
  const target = await runtimeTarget();
  assert.equal(targetKey(target), pin.target, 'Wrong npm platform');
  assert.equal(
    sha256(await fs.readFile(archive)),
    pin.sha256,
    'Corrupt upgrade archive',
  );
  const stage = await fs.mkdtemp(path.join(__dirname, '.install-'));
  try {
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
    await fs.symlink('../.env', path.join(source, '.env'));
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
