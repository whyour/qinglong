const assert = require('node:assert/strict');
const fs = require('node:fs');
const { createHash } = require('node:crypto');
const { collectBuildFiles } = require('./build-manifest.cjs');

const manifest = JSON.parse(fs.readFileSync('static/build-info.json', 'utf8'));
assert.match(process.env.SOURCE_COMMIT, /^[a-f0-9]{40}$/);
assert.equal(manifest.sourceCommit, process.env.SOURCE_COMMIT);
assert.equal(manifest.dirty, false);
assert.equal(manifest.version, 1);
assert.equal(
  manifest.lockfileSha256,
  createHash('sha256').update(fs.readFileSync('pnpm-lock.yaml')).digest('hex'),
);
const files = collectBuildFiles();
assert.ok(files['dist/index.html']);
assert.ok(Object.keys(files).every((name) => name.startsWith('dist/')));
assert.deepEqual(files, manifest.files);
