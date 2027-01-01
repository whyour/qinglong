const {
  verifiedBuildId,
} = require('../../scripts/publish-upgrade-bundles.cjs');

const [directory, indexes, branch] = process.argv.slice(2);
const buildId = verifiedBuildId({
  directory,
  indexes,
  branch,
  repository: 'whyour/qinglong',
  commit: process.env.GITHUB_SHA,
  version: require('../../package.json').version,
});
console.log(
  `Verified ${branch} upgrade artifacts from ${process.env.GITHUB_SHA}, build ${buildId}`,
);
