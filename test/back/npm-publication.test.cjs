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
  const docker = fs.readFileSync('deploy/docker/Dockerfile', 'utf8');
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
  assert.match(docker, /COPY deploy\/docker\/runtime\/ shell\//);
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
          for (const stable of ['true', 'false', '']) {
            const needs = { build: { outputs: { stable } } };
            assert.equal(
              vm.runInNewContext(promote.if, { github, needs }),
              allowed && stable === 'true',
              JSON.stringify({ github, stable }),
            );
          }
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
  const script = fs.readFileSync(
    'deploy/docker/publish-rust-preview.sh',
    'utf8',
  );
  assert.match(script, /develop:rust debian-dev:debian-rust/);
  assert.match(script, /skopeo copy .* --all /);
  assert.doesNotMatch(script, /--preserve-digests/);
  assert.ok(script.includes('cmp "$work/expected" "$work/published"'));
  const candidate = yaml.load(
    fs.readFileSync('.github/workflows/rust-candidate.yml', 'utf8'),
  );
  assert.ok(
    candidate.jobs['verify-release'].steps.some((step) =>
      step.run?.includes('bash deploy/docker/publish-rust-preview.sh rehearse'),
    ),
  );
});

test('only master builds and transfers the Python 3.11 artifacts', () => {
  const { jobs } = yaml.load(
    fs.readFileSync('.github/workflows/rust-candidate.yml', 'utf8'),
  );
  const pack = jobs.images.steps.find(
    (s) => s.env?.BUILDX_NO_DEFAULT_ATTESTATIONS,
  );
  assert.match(
    pack.run,
    /if \[\[ "\$GITHUB_REF" == refs\/heads\/master \]\]; then\s+docker buildx bake .* python311/,
  );
  for (const job of [
    jobs.images,
    jobs['verify-release'],
    workflow.jobs['promote-images'],
  ]) {
    const steps = job.steps.filter((s) =>
      (s.with?.pattern || s.with?.name || '').startsWith('python311-'),
    );
    assert.equal(steps.length, 1);
    assert.equal(steps[0].if, "github.ref == 'refs/heads/master'");
  }
  assert.doesNotMatch(
    JSON.stringify(workflow.jobs['rust-preview']),
    /python311-/,
  );
});

test('development requires only the default images, stable requires both matrices', (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ql-images-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const sha = 'a'.repeat(40);
  const targets = require('../../deploy/docker/targets.json').include;
  fs.mkdirSync(path.join(root, 'deploy/docker'), { recursive: true });
  for (const file of [
    'deploy/docker/targets.json',
    'package.json',
    'version.yaml',
  ])
    fs.copyFileSync(file, path.join(root, file));
  const digest = require('node:crypto')
    .createHash('sha256')
    .update('test')
    .digest('hex');
  const run = (file, args, branch) =>
    spawnSync('bash', [path.resolve('deploy/docker', file), ...args], {
      cwd: root,
      encoding: 'utf8',
      env: {
        ...process.env,
        GITHUB_SHA: sha,
        GITHUB_REF: 'refs/heads/' + branch,
      },
    });
  for (const role of ['rust', 'python311']) {
    const compat = role === 'python311';
    for (const { name, platform } of targets) {
      const folder = path.join(root, role + '-' + name + '-' + sha);
      fs.mkdirSync(path.join(folder, 'upgrade'), { recursive: true });
      const meta = {
        role: 'rust',
        revision: sha,
        ui: sha,
        platform,
        python: compat ? '3.11' : '3.12',
        binarySha256: digest,
        bundleSha256: digest,
        probe: { sourceCommit: sha, target: 'linux-' + name },
        image: 'sha256:' + digest,
        tag: (compat ? 'ql-rust-py311:' : 'ql-rust-check:') + name + '-' + sha,
      };
      fs.writeFileSync(path.join(folder, 'image.json'), JSON.stringify(meta));
      fs.writeFileSync(path.join(folder, 'image.tar.gz'), 'test');
      fs.writeFileSync(
        path.join(folder, 'SHA256SUMS'),
        digest + '  image.tar.gz\n',
      );
      if (!compat) {
        const archive = path.join(
          folder,
          'upgrade',
          'qinglong-' + sha + '-linux-' + name + '.tar.gz',
        );
        fs.writeFileSync(archive, 'test');
        fs.writeFileSync(
          archive + '.json',
          JSON.stringify({
            sha256: digest,
            rustUpgrade: { backendSha256: digest },
          }),
        );
      }
    }
    const branch = compat ? 'master' : 'develop';
    const check = run('check-release.sh', [root], branch);
    assert.equal(check.status, 0, check.stderr);
    assert.equal(
      JSON.parse(fs.readFileSync(path.join(root, 'release-inventory.json')))
        .length,
      compat ? 22 : 11,
    );
    const plan = run('release-images.sh', ['check', root, branch], branch);
    assert.equal(plan.status, 0, plan.stderr);
    assert.equal(plan.stdout.includes('-311'), compat);
    if (!compat) {
      assert.notEqual(run('check-release.sh', [root], 'master').status, 0);
      assert.notEqual(
        run('release-images.sh', ['check', root, 'master'], 'master').status,
        0,
      );
    }
  }
});

test('rolling develop stays numeric while RC builds remain isolated', () => {
  const candidate = yaml.load(
    fs.readFileSync('.github/workflows/rust-candidate.yml', 'utf8'),
  );
  const step = candidate.jobs.static.steps.find((s) => s.id === 'targets');
  const source = step.run.split('\n').slice(1).join('\n').split('\nNODE')[0];
  const run = (branch, version, base = '') => {
    const result = spawnSync(process.execPath, ['-e', source], {
      cwd: version ? fixture : process.cwd(),
      encoding: 'utf8',
      env: {
        ...process.env,
        GITHUB_REF: 'refs/heads/' + branch,
        GITHUB_BASE_REF: base,
        NODE_PATH: path.resolve('node_modules'),
      },
    });
    return result;
  };
  const fixture = fs.mkdtempSync(path.join(os.tmpdir(), 'ql-version-'));
  try {
    for (const name of ['deploy', 'scripts'])
      fs.symlinkSync(path.resolve(name), path.join(fixture, name), 'dir');
    const actual = run('codex/rust-check');
    assert.equal(actual.status, 0, actual.stderr);
    for (const version of ['3.0.0', '3.0.0-rc.1']) {
      fs.writeFileSync(
        path.join(fixture, 'package.json'),
        JSON.stringify({ version }),
      );
      fs.writeFileSync(
        path.join(fixture, 'version.yaml'),
        'version: ' + version + '\n',
      );
      for (const branch of ['develop', 'master', 'codex/rust-3.0-rc1']) {
        const github = {
          repository: 'whyour/qinglong',
          ref: 'refs/heads/' + branch,
          event_name: 'push',
          event: { deleted: false },
        };
        const result = run(branch, version);
        if (branch === 'develop' && version.includes('-')) {
          assert.match(
            result.stderr,
            /Keep the rolling develop version numeric/,
          );
          assert.match(
            run('topic', version, 'develop').stderr,
            /Keep the rolling develop version numeric/,
          );
          continue;
        }
        assert.equal(result.status, 0, result.stderr);
        const stable = result.stdout.match(/^stable=(.*)$/m)?.[1];
        assert.equal(stable, String(!version.includes('-')));
        const needs = { build: { outputs: { stable } } };
        assert.equal(
          require('node:vm').runInNewContext(
            workflow.jobs['promote-images'].if,
            { github, needs },
          ),
          !version.includes('-') && ['develop', 'master'].includes(branch),
        );
      }
    }
  } finally {
    fs.rmSync(fixture, { recursive: true, force: true });
  }
});

test('RC is a separate manual promotion of the reviewed revision only', () => {
  const rc = yaml.load(
    fs.readFileSync('.github/workflows/release-rc.yml', 'utf8'),
  );
  assert.deepEqual(Object.keys(rc.on), ['workflow_call']);
  const review = yaml.load(
    fs.readFileSync('.github/workflows/release-readiness.yml', 'utf8'),
  );
  assert.equal(
    review.jobs['release-rc'].uses,
    './.github/workflows/release-rc.yml',
  );
  assert.equal(review.on.workflow_dispatch.inputs.rc_commit.default, '');
  assert.equal(review.on.workflow_dispatch.inputs.rc_version.default, '');
  assert.equal(rc.jobs.build.with.publish_rc, true);
  assert.match(
    review.jobs['release-rc'].if,
    /github.event_name == 'workflow_dispatch'/,
  );
  const { guard, build } = rc.jobs;
  assert.equal(build.needs, 'guard');
  assert.equal(build.uses, './.github/workflows/rust-candidate.yml');
  const inputs = { version: '3.0.0-rc.1', commit: 'a'.repeat(40) };
  const allowed = (overrides = {}) =>
    require('node:vm').runInNewContext(guard.if, {
      inputs,
      github: {
        repository: 'whyour/qinglong',
        event_name: 'workflow_dispatch',
        ref: 'refs/heads/codex/rust-' + inputs.version,
        sha: inputs.commit,
        ...overrides,
      },
      format: (value, arg) => value.replace('{0}', arg),
    });
  assert.ok(allowed());
  for (const overrides of [
    { event_name: 'push' },
    { ref: 'refs/heads/develop' },
    { ref: 'refs/heads/master' },
    { sha: 'b'.repeat(40) },
    { repository: 'fork/qinglong' },
  ])
    assert.ok(!allowed(overrides));
  for (const name of [
    'promote-images',
    'publish-upgrade-bundles',
    'publish-panel-npm',
  ])
    assert.equal(rc.jobs[name].environment, 'rc');
  const scripts = JSON.stringify(rc.jobs);
  assert.match(scripts, /--tag rc /);
  assert.doesNotMatch(
    scripts,
    /--tag latest|publish artifacts develop|publish artifacts master/,
  );
});

test('rehearsal reads only tags produced for that channel', () => {
  const candidate = yaml.load(
    fs.readFileSync('.github/workflows/rust-candidate.yml', 'utf8'),
  );
  const source = candidate.jobs['verify-release'].steps.find((step) =>
    step.run?.includes('check-release.sh'),
  ).run;
  const check = 'deploy/docker/check-release.sh artifacts';
  const images = 'deploy/docker/release-images.sh rehearse artifacts ';
  const preview = 'deploy/docker/publish-rust-preview.sh rehearse';
  for (const [branch, version, expected] of [
    ['codex/rust-3.0.0-rc.1', '3.0.0-rc.1', [images + 'rc']],
    ['codex/rust-check', '3.0.0', [images + 'develop', preview]],
    ['develop', '3.0.0', [images + 'develop', preview]],
    ['master', '3.0.0', [images + 'master']],
  ]) {
    const result = spawnSync(
      'bash',
      ['-ec', 'bash() { echo "$*"; }\njq() { echo "$VERSION"; }\n' + source],
      {
        encoding: 'utf8',
        env: { GITHUB_REF: 'refs/heads/' + branch, VERSION: version },
      },
    );
    assert.equal(result.status, 0, result.stderr);
    assert.deepEqual(result.stdout.trim().split('\n'), [check, ...expected]);
  }
});

test('npm applies the RC default only after reading .env', () => {
  const source = fs.readFileSync('scripts/npm-panel/launch.sh', 'utf8');
  assert.ok(source.includes('node "$root/environment.cjs"'));
  assert.ok(
    source.indexOf('export QL_BRANCH=rc') >
      source.indexOf('node "$root/environment.cjs"'),
  );
  assert.match(source, /if \[\[ -z \$QL_BRANCH \]\] && grep -Eq/);
});
