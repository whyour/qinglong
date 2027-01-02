// Rehearse both unmodified official index formats with the actual CI packages.
// Only the indexes are exported. The input directories are disposable downloads.
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const {
  buildChannelIndex,
  platforms,
} = require('../../scripts/publish-upgrade-bundles.cjs');
const [input, output, commit, buildId, installer] = process.argv.slice(2);
assert.match(commit, /^[0-9a-f]{40}$/);
const directory = path.join(input, 'verified');
fs.mkdirSync(directory);
fs.mkdirSync(output, { recursive: true });
fs.copyFileSync(installer, path.join(directory, 'install-bundle.cjs'));
let version;
for (const target of platforms) {
  const root = path.join(input, 'rust-' + target.slice(6) + '-' + commit);
  const image = JSON.parse(fs.readFileSync(path.join(root, 'image.json')));
  const filename = 'qinglong-' + commit + '-' + target + '.tar.gz';
  const source = path.join(root, 'upgrade', filename);
  const record = JSON.parse(fs.readFileSync(source + '.json'));
  assert.equal(image.role, 'rust');
  assert.equal(image.revision, commit);
  assert.equal(image.probe.target, target);
  assert.equal(image.bundleSha256, record.sha256);
  assert.equal(image.binarySha256, record.rustUpgrade.backendSha256);
  version ??= record.version;
  for (const suffix of ['', '.json'])
    fs.linkSync(source + suffix, path.join(directory, filename + suffix));
}
const branches = ['develop', 'master'];
if (/^\d+\.\d+\.\d+-rc\.(0|[1-9]\d*)$/.test(version)) branches.push('rc');
if (process.env.GITHUB_REF === 'refs/heads/rust') branches.push('rust');
for (const branch of branches) {
  const { index } = buildChannelIndex({
    rustChannel: true,
    directory,
    commit,
    repository: 'whyour/qinglong',
    branch,
    version,
    buildId,
  });
  fs.writeFileSync(
    path.join(output, branch + '.json'),
    JSON.stringify(index) + '\n',
    { flag: 'wx' },
  );
}
