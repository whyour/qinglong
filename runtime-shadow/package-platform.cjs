// Run in the target image against a clean git archive and frozen production deps.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { execFileSync } = require('node:child_process');
const path = require('node:path');
const { createHash } = require('node:crypto');
const root = process.cwd();
const { verifyUpgrade } = require(path.join(
  root,
  'cli/src/internal/maintenance/upgradeArtifacts.cjs',
));
const { collectBuildFiles } = require(path.join(
  root,
  'docker/build-manifest.cjs',
));
const { buildBundle } = require(path.join(
  root,
  'scripts/build-upgrade-bundle.cjs',
));

async function packageNativeBundle() {
  const assets = path.join(root, 'static');
  const manifest = await verifyUpgrade(root, assets);
  assert.equal(manifest.sourceCommit, process.env.QL_RUST_SOURCE_COMMIT);
  const name = 'build/qinglong-runtime-shadow';
  const executable = path.join(assets, name);
  fs.copyFileSync('/native', executable, fs.constants.COPYFILE_EXCL);
  fs.chmodSync(executable, 0o755);
  const slots = execFileSync(executable, ['--cron-slots'], {
    input: '{"schedule":"0 * * * * *","after":1704067200000,"count":1}\n',
    timeout: 15000,
    encoding: 'utf8',
  });
  assert.deepEqual(JSON.parse(slots), [1704067260000]);
  const probe = JSON.parse(
    execFileSync(executable, ['--upgrade-probe'], {
      timeout: 30000,
      encoding: 'utf8',
    }),
  );
  assert.equal(probe.format, 1);
  assert.equal(probe.sourceCommit, manifest.sourceCommit);
  assert.equal(probe.sqlite, 42);
  assert.equal(probe.slot, 2208988860000);
  const rustUpgrade = {
    format: 1,
    node: process.version,
    napi: Number(process.versions.napi),
    nodeSha256: createHash('sha256')
      .update(fs.readFileSync(process.execPath))
      .digest('hex'),
  };
  const files = collectBuildFiles(assets);
  // Never refresh the checksums of pre-existing UI or backend files.
  assert.deepEqual(files, { ...manifest.files, [name]: files[name] });
  fs.writeFileSync(
    path.join(assets, 'build-info.json'),
    JSON.stringify({ ...manifest, files, rustUpgrade }, null, 2) + '\n',
  );
  const record = await buildBundle(root, '/out');
  assert.equal(record.target, probe.target);
  assert.equal(record.rustUpgrade.backendSha256, files[name]);
  assert.equal(record.sourceCommit, manifest.sourceCommit);
  assert.ok(record.size > 0 && record.size <= 512 * 1024 ** 2);
  console.log('Verified native SHA-256', files[name]);
}

packageNativeBundle().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
