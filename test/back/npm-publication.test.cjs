const assert = require('node:assert/strict');
const test = require('node:test');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const yaml = require('js-yaml');
const workflow = yaml.load(
  fs.readFileSync('.github/workflows/build-docker-image.yml', 'utf8'),
);
test('the image release workflow has no registry, npm or tag writer', () => {
  assert.equal(
    workflow.jobs.build.uses,
    './.github/workflows/rust-candidate.yml',
  );
  assert.equal(workflow.on.workflow_dispatch.inputs.npm_rc_version, undefined);
  const candidate = yaml.load(
    fs.readFileSync('.github/workflows/rust-candidate.yml', 'utf8'),
  );
  for (const job of [workflow.jobs.build, ...Object.values(candidate.jobs)]) {
    assert.doesNotMatch(
      JSON.stringify(job),
      /npm publish|docker push|gh release|docker\/login-action|:write\b|:"write"/,
    );
  }
});

test('a legacy installation does not get packed into the standalone image', () => {
  const docker = fs.readFileSync('docker/Dockerfile', 'utf8');
  const ignore = fs.readFileSync('.dockerignore', 'utf8').split('\n');
  assert.doesNotMatch(
    docker,
    /COPY back|pnpm build:back|COPY .*static\/build\/|npm .*-g .*pm2/,
  );
  for (const name of [
    'back',
    'shell/start*.sh',
    'shell/panel-*.sh',
    'shell/upgrade.cjs',
    'shell/install-*.cjs',
  ])
    assert.ok(ignore.includes(name));
  assert.match(docker, /COPY docker\/runtime\/ shell\//);
});
