// Stage immutable, digest-addressed archives outside the channel index Git tree.
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const assert = require('node:assert/strict');
const { verifiedBuildId } = require('./publish-upgrade-bundles.cjs');
function stage(directory, indexes, branch, destination, env = process.env) {
  const buildId = verifiedBuildId(
    {
      directory,
      indexes,
      branch,
      repository: 'whyour/qinglong',
      commit: env.GITHUB_SHA,
      version: require('../package.json').version,
    },
    env,
  );
  assert.ok(['develop', 'master'].includes(branch));
  const bytes = fs.readFileSync(path.join(indexes, branch + '.json'));
  const index = JSON.parse(bytes);
  assert.deepEqual(bytes, Buffer.from(JSON.stringify(index) + '\n'));
  fs.mkdirSync(destination);
  for (const [target, item] of Object.entries(index.packages)) {
    const source = path.join(
      directory,
      'qinglong-' + index.sourceCommit + '-' + target + '.tar.gz',
    );
    const data = fs.readFileSync(source);
    assert.equal(
      crypto.createHash('sha256').update(data).digest('hex'),
      item.sha256,
    );
    fs.copyFileSync(
      source,
      path.join(destination, item.sha256 + '.tar.gz'),
      fs.constants.COPYFILE_EXCL,
    );
  }
  fs.writeFileSync(path.join(destination, 'latest.json'), bytes, {
    flag: 'wx',
  });
  console.log('Verified mirror snapshot', branch, buildId);
}
module.exports = { stage };
if (require.main === module) stage(...process.argv.slice(2));
