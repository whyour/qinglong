// Project the exact rehearsal bytes onto static hosts without requiring Range
// support or indexing a mutable package filename. Never include CI credentials.
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const assert = require('node:assert/strict');
const { verifiedBuildId } = require('./publish-upgrade-bundles.cjs');
const chunk = 512 * 1024;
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
    const dir = path.join(destination, item.sha256);
    fs.mkdirSync(dir);
    const check = crypto.createHash('sha256');
    for (let offset = 0; offset < data.length; offset += chunk) {
      const out = path.join(dir, String(offset));
      fs.writeFileSync(out, data.subarray(offset, offset + chunk), {
        flag: 'wx',
      });
      check.update(fs.readFileSync(out));
    }
    assert.equal(check.digest('hex'), item.sha256);
  }
  if (env.UPGRADE_SIGNING_KEY || env.UPGRADE_VERIFY_KEY) {
    assert.ok(
      env.UPGRADE_SIGNING_KEY && env.UPGRADE_VERIFY_KEY,
      'Both signing and verification keys are required',
    );
    const key = crypto.createPrivateKey(env.UPGRADE_SIGNING_KEY);
    assert.equal(key.asymmetricKeyType, 'ed25519');
    const pub = crypto.createPublicKey(key).export({ format: 'jwk' });
    assert.ok(
      Buffer.from(pub.x, 'base64url').toString('hex') ===
        env.UPGRADE_VERIFY_KEY,
      'Unexpected signing key',
    );
    const signature = crypto.sign(null, bytes, key);
    assert.ok(
      crypto.verify(null, bytes, crypto.createPublicKey(key), signature),
    );
    fs.writeFileSync(path.join(destination, 'latest.sig'), signature, {
      flag: 'wx',
    });
  }
  fs.writeFileSync(path.join(destination, 'latest.json'), bytes, {
    flag: 'wx',
  });
  console.log('Verified mirror snapshot', branch, buildId);
}
module.exports = { stage };
if (require.main === module) stage(...process.argv.slice(2));
