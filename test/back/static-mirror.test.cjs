const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const { execFileSync, spawnSync } = require('node:child_process');
const { writeManifest } = require('../helpers/upgrade-fixture.cjs');

test('the new panel cannot overwrite legacy Node static snapshots', () => {
  const workflow = require('js-yaml').load(
    fs.readFileSync('.github/workflows/build-docker-image.yml', 'utf8'),
  );
  const writers = Object.values(workflow.jobs)
    .flatMap((job) => job.steps || [])
    .filter((step) => step.run?.includes('publish-static.sh'));
  assert.equal(writers.length, 1);
  assert.match(writers[0].run, /node deploy\/docker\/verify-ui\.cjs/);
  assert.ok(writers[0].run.trim().endsWith('"rust-$GITHUB_REF_NAME" branch'));
  assert.equal(workflow.jobs['rust-static'].needs, 'promote-images');
  assert.doesNotMatch(JSON.stringify(workflow), /publish-upgrade-info/);
});

test('static mirror receives complete orphan snapshots of each requested branch and reports rejection', (t) => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ql-static-mirror-'));
  t.after(() => fs.rmSync(tmp, { recursive: true, force: true }));
  const source = path.join(tmp, 'source'),
    target = path.join(tmp, 'target.git');
  const git = (...args) =>
    execFileSync('git', args, { encoding: 'utf8', stdio: 'pipe' }).trim();
  git('init', source);
  git('init', '--bare', target);
  git('-C', source, 'config', 'user.name', 'Fixture');
  git('-C', source, 'config', 'user.email', 'fixture@example.invalid');
  const script = path.resolve('scripts/sync-static.sh');
  const env = { ...process.env, QL_STATIC_SOURCE: source };
  for (const branch of ['master', 'develop']) {
    git('-C', source, 'checkout', '--orphan', branch);
    fs.writeFileSync(path.join(source, 'build-info.json'), branch);
    git('-C', source, 'add', '.');
    git('-C', source, 'commit', '-m', branch);
    execFileSync('bash', [script, target, branch], { env, stdio: 'pipe' });
    assert.equal(
      git('-C', target, 'rev-parse', branch),
      git('-C', source, 'rev-parse', branch),
    );
    assert.equal(
      git('-C', target, 'rev-parse', '--is-shallow-repository'),
      'false',
    );
  }
  fs.writeFileSync(
    path.join(target, 'hooks/pre-receive'),
    '#!/bin/sh\nexit 1\n',
    { mode: 0o755 },
  );
  fs.writeFileSync(path.join(source, 'build-info.json'), 'next');
  git('-C', source, 'add', '.');
  git('-C', source, 'commit', '-m', 'next');
  assert.notEqual(
    spawnSync('bash', [script, target, 'develop'], { env }).status,
    0,
  );
});

test('manual static mirror jobs select existing refs only', () => {
  const workflow = require('js-yaml').load(
    fs.readFileSync('.github/workflows/build-docker-image.yml', 'utf8'),
  );
  for (const name of ['sync-existing-static', 'verify-existing-static-gitee']) {
    assert.match(
      workflow.jobs[name].if,
      /workflow_dispatch.*inputs.static_sync_only/,
    );
    assert.equal(workflow.jobs[name].needs, undefined);
  }
});

test('version static snapshots retain a matching branch and Git tag on all three remotes', (t) => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ql-version-static-'));
  t.after(() => fs.rmSync(tmp, { recursive: true, force: true }));
  const source = path.join(tmp, 'source');
  const git = (...args) =>
    execFileSync('git', args, { encoding: 'utf8', stdio: 'pipe' }).trim();
  git('init', source);
  git('-C', source, 'config', 'user.name', 'Fixture');
  git('-C', source, 'config', 'user.email', 'fixture@example.invalid');
  fs.writeFileSync(path.join(source, 'version.yaml'), 'version: 2.22.0\n');
  fs.writeFileSync(path.join(source, '.gitignore'), 'static/\n');
  fs.writeFileSync(path.join(source, 'pnpm-lock.yaml'), 'fixture lock\n');
  git('-C', source, 'add', '.');
  git('-C', source, 'commit', '-m', 'source');
  const staticRoot = path.join(source, 'static');
  for (const filename of ['dist/index.html', 'dist/.well-known/config']) {
    fs.mkdirSync(path.dirname(path.join(staticRoot, filename)), {
      recursive: true,
    });
    fs.writeFileSync(path.join(staticRoot, filename), filename);
  }
  writeManifest(source, staticRoot);
  const manifestFile = path.join(staticRoot, 'build-info.json');
  const manifest = JSON.parse(fs.readFileSync(manifestFile));
  manifest.sourceCommit = git('-C', source, 'rev-parse', 'HEAD');
  fs.writeFileSync(manifestFile, JSON.stringify(manifest));
  const remotes = ['github', 'gitlab', 'gitee'].map((name) =>
    path.join(tmp, `${name}.git`),
  );
  for (const remote of remotes) git('init', '--bare', remote);
  const publish = path.resolve('scripts/publish-static.sh'),
    sync = path.resolve('scripts/sync-static.sh');
  const options = { cwd: source, stdio: 'pipe', env: process.env };
  fs.mkdirSync(path.join(staticRoot, 'build'));
  fs.writeFileSync(path.join(staticRoot, 'build/app.js'), 'legacy');
  assert.notEqual(
    spawnSync('bash', [publish, remotes[0], 'master', 'branch'], options)
      .status,
    0,
  );
  fs.rmSync(path.join(staticRoot, 'build'), { recursive: true });
  execFileSync('bash', [publish, remotes[0], 'master', 'branch'], options);
  execFileSync('bash', [publish, remotes[0], 'v2.22.0', 'tag'], options);
  for (const remote of remotes.slice(1))
    execFileSync('bash', [sync, remote, 'v2.22.0', 'tag'], {
      ...options,
      env: { ...process.env, QL_STATIC_SOURCE: remotes[0] },
    });
  const snapshot = git('-C', remotes[0], 'rev-parse', 'refs/heads/v2.22.0');
  for (const remote of remotes) {
    assert.equal(
      git('-C', remote, 'rev-parse', 'refs/heads/v2.22.0'),
      snapshot,
    );
    assert.equal(git('-C', remote, 'rev-parse', 'refs/tags/v2.22.0'), snapshot);
    assert.equal(
      git('-C', remote, 'show', 'v2.22.0:dist/.well-known/config'),
      'dist/.well-known/config',
    );
  }
  assert.notEqual(
    spawnSync('bash', [publish, remotes[0], 'v2.23.0', 'tag'], options).status,
    0,
  );
  assert.equal(
    spawnSync('git', [
      '-C',
      remotes[0],
      'rev-parse',
      '--verify',
      'refs/tags/v2.23.0',
    ]).status,
    128,
  );
});

test('static backfill uses existing snapshots and skips all source, build and image publication jobs', () => {
  const workflow = require('js-yaml').load(
    fs.readFileSync('.github/workflows/build-docker-image.yml', 'utf8'),
  );
  assert.equal(
    workflow.on.workflow_dispatch.inputs.static_sync_only.default,
    false,
  );
  const job = workflow.jobs['sync-existing-static'];
  assert.match(job.if, /workflow_dispatch.*inputs.static_sync_only/);
  assert.deepEqual(job.strategy.matrix.mirror, ['gitlab']);
  const sync = job.steps.find((step) => step.run);
  assert.equal(sync.env.STATIC_REF, '${{ inputs.static_ref }}');
  assert.equal(sync.env.STATIC_REF_TYPE, '${{ inputs.static_ref_type }}');
  assert.match(sync.run, /bash scripts\/sync-static.sh/);
  assert.doesNotMatch(sync.run, /publish-static|docker|pub.sh/);
  assert.equal(workflow.jobs.code_gitlab, undefined);
  assert.match(workflow.jobs.build.if, /!inputs.static_sync_only/);
});

test('static publication and manual backfills refuse native upgrade refs before accessing Git', () => {
  for (const name of ['publish-static', 'sync-static']) {
    for (const channel of ['master', 'develop']) {
      const result = spawnSync(
        'bash',
        [
          'scripts/' + name + '.sh',
          '/no-such-repository',
          'upgrade-rust-' + channel,
          'branch',
        ],
        { encoding: 'utf8' },
      );
      assert.equal(result.status, 2);
      assert.match(result.stderr, /not UI snapshots/);
    }
  }
});
