const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const { createHash } = require('node:crypto');
const targets = require('../../docker/targets.json')
  .include.map(({ name }) => 'linux-' + name)
  .sort();

// Bind every supported platform to the actual, immutable master assets. The
// rolling latest.json must never determine what an older npm version installs.
module.exports = function registryPins(file, directory, commit, version) {
  const index = JSON.parse(fs.readFileSync(file));
  assert.equal(index.channel, 'master');
  assert.equal(index.version, version);
  assert.equal(version, require('../../package.json').version);
  assert.match(version, /^\d+\.\d+\.\d+$/);
  assert.equal(index.sourceCommit, commit);
  assert.match(index.buildId, /^\d+-\d+$/);
  assert.deepEqual(Object.keys(index.packages).sort(), targets);
  const platforms = {};
  for (const target of targets) {
    const { url, size, sha256, rustUpgrade } = index.packages[target];
    const base = 'qinglong-' + commit + '-' + target;
    assert.equal(
      url,
      'https://github.com/whyour/qinglong/releases/download/upgrade-rust-v' +
        version +
        '/' +
        base +
        '-' +
        index.buildId +
        '.tar.gz',
    );
    const archive = path.join(directory, base + '.tar.gz');
    assert.equal(fs.statSync(archive).size, size);
    assert.ok(size > 0 && size <= 512 * 1024 ** 2);
    assert.equal(
      createHash('sha256').update(fs.readFileSync(archive)).digest('hex'),
      sha256,
    );
    assert.equal(rustUpgrade.target, target);
    assert.equal(rustUpgrade.sourceCommit, commit);
    assert.match(rustUpgrade.backendSha256, /^[a-f0-9]{64}$/);
    platforms[target] = {
      url,
      size,
      sha256,
      backendSha256: rustUpgrade.backendSha256,
    };
  }
  return platforms;
};
