// Only this dependency-free step receives the environment signing secret.
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');

function verify(bytes, signature, pin) {
  assert.match(
    pin || '',
    /^[a-f0-9]{64}$/,
    'Missing or invalid upgrade public key',
  );
  const publicKey = crypto.createPublicKey({
    key: {
      kty: 'OKP',
      crv: 'Ed25519',
      x: Buffer.from(pin, 'hex').toString('base64url'),
    },
    format: 'jwk',
  });
  assert.ok(
    signature.length === 64 && crypto.verify(null, bytes, publicKey, signature),
    'Upgrade signature mismatch',
  );
}

function sign(bytes, env) {
  assert.ok(env.UPGRADE_SIGNING_KEY, 'Missing upgrade signing key');
  const key = crypto.createPrivateKey(env.UPGRADE_SIGNING_KEY);
  assert.equal(key.asymmetricKeyType, 'ed25519');
  const signature = crypto.sign(null, bytes, key);
  verify(bytes, signature, env.UPGRADE_VERIFY_KEY);
  return signature;
}

function signRelease(bytes, inventory, env) {
  assert.ok(['develop', 'master'].includes(env.GITHUB_REF_NAME));
  const index = JSON.parse(bytes);
  assert.equal(index.channel, env.GITHUB_REF_NAME);
  assert.equal(index.sourceCommit, env.GITHUB_SHA);
  const build = /^([1-9]\d*)-([1-9]\d*)$/.exec(index.buildId);
  assert.ok(
    build &&
      build[1] === env.GITHUB_RUN_ID &&
      BigInt(build[2]) <= BigInt(env.GITHUB_RUN_ATTEMPT),
    'Unexpected upgrade build',
  );
  assert.equal(index.format, 2);
  assert.equal(Object.keys(index.packages).length, 11);
  assert.equal(inventory.length, 22);
  for (const [target, item] of Object.entries(index.packages)) {
    for (const python of ['3.11', '3.12']) {
      const matches = inventory.filter(
        (image) => image.probe.target === target && image.python === python,
      );
      assert.equal(matches.length, 1);
      const [image] = matches;
      assert.equal(image.revision, env.GITHUB_SHA);
      assert.equal(image.upgradeVerifyKey, env.UPGRADE_VERIFY_KEY);
      assert.equal(image.binarySha256, item.rustUpgrade.backendSha256);
      if (python === '3.12') assert.equal(image.bundleSha256, item.sha256);
    }
  }
  return sign(bytes, env);
}

module.exports = { sign, verify, signRelease };
if (require.main === module) {
  const signature = signRelease(
    fs.readFileSync(process.argv[2]),
    JSON.parse(fs.readFileSync(process.argv[3])),
    process.env,
  );
  fs.writeFileSync('latest.sig', signature, { flag: 'wx' });
}
