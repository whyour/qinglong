const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { buildChannelIndex } = require('../scripts/publish-upgrade-bundles.cjs');

const [directory, indexes, branch] = process.argv.slice(2);
const {
  GITHUB_SHA: commit,
  GITHUB_RUN_ID: run,
  GITHUB_RUN_ATTEMPT: attempt,
} = process.env;
const { version } = require('../package.json');
assert.ok(
  ['master', 'develop'].includes(branch) ||
    (branch === 'rust' && process.env.GITHUB_REF === 'refs/heads/rust'),
);
const { index } = buildChannelIndex({
  directory,
  commit,
  repository: 'whyour/qinglong',
  branch,
  version,
  buildId: `${run}-${attempt}`,
  rustChannel: true,
});
const tested = JSON.parse(
  fs.readFileSync(path.join(indexes, branch + '.json'), 'utf8'),
);
assert.deepEqual(index, tested);
assert.equal(Object.keys(index.packages).length, 11);
console.log(`Verified ${branch} upgrade artifacts from ${commit}`);
