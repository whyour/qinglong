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
test('the candidate and reusable build have no registry, npm or tag writer', () => {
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

test('only a successful official channel push can promote tested artifacts', () => {
  const promote = workflow.jobs['promote-images'];
  assert.equal(promote.needs, 'build');
  assert.equal(promote.permissions.packages, 'write');
  assert.deepEqual(workflow.permissions, { contents: 'read', actions: 'read' });
  const vm = require('node:vm');
  for (const ref of [
    'refs/heads/develop',
    'refs/heads/master',
    'refs/heads/experiment',
    'refs/heads/codex/rust-promotion',
    'refs/tags/v2.25.0',
  ]) {
    for (const event_name of ['push', 'pull_request', 'workflow_dispatch']) {
      for (const repository of ['whyour/qinglong', 'fork/qinglong']) {
        for (const deleted of [false, true]) {
          const github = { event_name, repository, ref, event: { deleted } };
          assert.equal(
            vm.runInNewContext(workflow.jobs['publish-panel-npm'].if, {
              github,
            }),
            !deleted &&
              repository === 'whyour/qinglong' &&
              event_name === 'push' &&
              ref === 'refs/heads/master',
          );
          const allowed =
            !deleted &&
            repository === 'whyour/qinglong' &&
            event_name === 'push' &&
            ['refs/heads/develop', 'refs/heads/master'].includes(ref);
          assert.equal(
            vm.runInNewContext(promote.if, { github }),
            allowed,
            JSON.stringify(github),
          );
        }
      }
    }
  }
  const panel = workflow.jobs['publish-panel-npm'];
  assert.deepEqual(panel.needs, [
    'build',
    'publish-upgrade-bundles',
    'mirror-upgrades',
  ]);
  assert.equal(panel.permissions['id-token'], 'write');
  assert.match(panel.steps.at(-1).run, /npm publish.*--ignore-scripts/);
  const release = workflow.jobs['publish-upgrade-bundles'];
  assert.deepEqual(release.needs, ['promote-images', 'rust-static']);
  assert.match(release.steps.at(-2).run, /verify-release-index/);
  assert.match(release.steps.at(-1).run, /publish-upgrade-bundles/);
  assert.doesNotMatch(
    JSON.stringify({
      ...workflow,
      jobs: { ...workflow.jobs, 'publish-panel-npm': undefined },
    }),
    /npm publish|docker\/build-push-action/,
  );
  const { jobs } = yaml.load(
    fs.readFileSync('.github/workflows/rust-candidate.yml', 'utf8'),
  );
  for (const name of ['regression', 'baseline', 'channels', 'transition'])
    assert.equal(jobs[name].if, undefined);
  assert.ok(
    jobs.transition.needs.includes('baseline') &&
      jobs.transition.needs.includes('channels'),
  );
});

test('rehearse both registries with verified archives and no public credentials', () => {
  const jobs = yaml.load(
    fs.readFileSync('.github/workflows/rust-candidate.yml', 'utf8'),
  ).jobs;
  const rehearsal = jobs['verify-release'];
  assert.equal(
    rehearsal['runs-on'],
    workflow.jobs['promote-images']['runs-on'],
  );
  assert.equal(rehearsal['runs-on'], 'ubuntu-22.04');
  assert.deepEqual(rehearsal.services.registry.ports, [
    '127.0.0.1:5000:5000',
    '127.0.0.1:5001:5000',
  ]);
  assert.ok(workflow.on.push.branches.includes('codex/rust-*'));
  assert.match(workflow.jobs.build.if, /refs\/heads\/codex\/rust-/);
  const steps = JSON.stringify(rehearsal.steps);
  assert.match(steps, /release-images\.sh rehearse artifacts develop/);
  assert.doesNotMatch(steps, /login-action|release-images\.sh publish/);
});

test('preview is a manual, owner-only copy from an identical verified commit', () => {
  const job = workflow.jobs['rust-preview'];
  const github = {
    event_name: 'workflow_dispatch',
    actor: 'whyour',
    repository_owner: 'whyour',
    repository: 'whyour/qinglong',
    ref: 'refs/heads/codex/rust-develop-promotion',
  };
  const allowed = (changes = {}, inputs = { rust_preview_run: '42' }) =>
    Boolean(
      require('node:vm').runInNewContext(job.if, {
        github: { ...github, ...changes },
        inputs,
      }),
    );
  assert.ok(allowed());
  assert.ok(!allowed({}, {}));
  assert.ok(!allowed({ event_name: 'push' }));
  assert.ok(!allowed({ actor: 'other' }));
  assert.ok(!allowed({ repository: 'other/qinglong' }));
  assert.ok(!allowed({ ref: 'refs/heads/develop' }));
  assert.ok(!allowed({ ref: 'refs/heads/master' }));
  assert.equal(job.permissions.contents, 'read');
  assert.match(JSON.stringify(job.steps), /head_sha == \$sha/);
  assert.equal(workflow.jobs['rust-static'].needs, 'promote-images');
  const script = fs.readFileSync('docker/publish-rust-preview.sh', 'utf8');
  assert.match(
    script,
    /develop:rust develop-311:rust-311 debian-dev:debian-rust debian-dev-311:debian-rust-311/,
  );
  assert.match(script, /skopeo copy .* --all /);
  assert.doesNotMatch(script, /--preserve-digests/);
  assert.ok(script.includes('cmp "$work/expected" "$work/published"'));
  const candidate = yaml.load(
    fs.readFileSync('.github/workflows/rust-candidate.yml', 'utf8'),
  );
  assert.ok(
    candidate.jobs['verify-release'].steps.some((step) =>
      step.run?.includes('bash docker/publish-rust-preview.sh rehearse'),
    ),
  );
});
