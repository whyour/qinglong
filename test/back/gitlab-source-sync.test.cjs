const assert = require('node:assert/strict');
const { execFileSync, spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');
const yaml = require('js-yaml');

const workflow = yaml.load(
  fs.readFileSync('.github/workflows/sync-gitlab-source.yml', 'utf8'),
);
const step = workflow.jobs.sync.steps[0];

test('source mirroring includes CLI-only pushes and runs independently of publication', () => {
  assert.deepEqual(workflow.on.push, {
    branches: ['develop', 'master'],
    tags: ['v*'],
  });
  assert.equal(
    workflow.on.workflow_dispatch.inputs.version_tag.required,
    false,
  );
  assert.equal(step.env.MIRROR_SSH_KEY, '${{ secrets.GITLAB_SSH_PK }}');
  assert.match(workflow.jobs.sync.if, /!github\.event\.deleted/);
  assert.deepEqual(Object.keys(workflow.jobs), ['sync']);
  assert.equal(workflow.jobs.sync.steps.length, 1);
  assert.doesNotMatch(
    step.run,
    /--force|--mirror|--all\b|npm |docker |pub\.sh/,
  );
});

test('source sync pushes only requested refs and fails on drift or rejection', (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ql-source-sync-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const source = path.join(dir, 'github');
  const target = path.join(dir, 'gitlab.git');
  // Run the actual workflow body against file remotes only.
  const env = {
    PATH: process.env.PATH,
    HOME: dir,
    TMPDIR: dir,
    GIT_CONFIG_NOSYSTEM: '1',
    GIT_ALLOW_PROTOCOL: 'file',
    MIRROR_SSH_KEY: 'fixture',
    GITHUB_EVENT_NAME: 'workflow_dispatch',
    VERSION_TAG: '',
  };
  const git = (...args) =>
    execFileSync('git', args, { env, encoding: 'utf8', stdio: 'pipe' }).trim();
  const sync = (vars = {}) =>
    spawnSync('bash', ['-c', step.run], {
      env: { ...env, ...vars },
      encoding: 'utf8',
      cwd: dir,
    });
  const refs = (repo) => git('-C', repo, 'show-ref', '--dereference');
  git('init', '-b', 'develop', source);
  git('init', '--bare', target);
  git('config', '--global', 'user.name', 'Fixture');
  git('config', '--global', 'user.email', 'fixture@example.invalid');
  git(
    'config',
    '--global',
    'url.' + source + '.insteadOf',
    'https://github.com/whyour/qinglong.git',
  );
  git(
    'config',
    '--global',
    'url.' + target + '.insteadOf',
    'git@gitlab.com:whyour/qinglong.git',
  );
  git('-C', source, 'commit', '--allow-empty', '-m', 'panel');
  git('-C', source, 'tag', '-a', 'v1.0.0', '-m', 'release');
  git('-C', source, 'commit', '--allow-empty', '-m', 'cli');
  git('-C', source, 'branch', 'master');
  const branch = sync({
    GITHUB_EVENT_NAME: 'push',
    GITHUB_REF: 'refs/heads/develop',
  });
  assert.equal(branch.status, 0, branch.stderr);
  assert.equal(
    refs(target),
    git('-C', source, 'show-ref', '--verify', 'refs/heads/develop'),
  );
  const tag = sync({
    GITHUB_EVENT_NAME: 'push',
    GITHUB_REF: 'refs/tags/v1.0.0',
  });
  assert.equal(tag.status, 0, tag.stderr);
  assert.doesNotMatch(refs(target), /refs\/heads\/master/);
  const before = refs(target);
  for (const vars of [
    { MIRROR_SSH_KEY: '' },
    { VERSION_TAG: 'v1:refs/heads/other' },
    { VERSION_TAG: 'v404' },
  ]) {
    assert.notEqual(sync(vars).status, 0);
    assert.equal(refs(target), before);
  }
  const manual = sync({ VERSION_TAG: 'v1.0.0' });
  assert.equal(manual.status, 0, manual.stderr);
  assert.equal(refs(target), refs(source));

  const synced = refs(target);
  git('-C', source, 'commit', '--allow-empty', '-m', 'next');
  git('-C', source, 'tag', 'v2.0.0');
  git('-C', source, 'tag', '-f', 'v1.0.0');
  assert.notEqual(sync({ VERSION_TAG: 'v1.0.0' }).status, 0);
  assert.equal(
    refs(target),
    synced,
    'a conflicting tag must reject the entire push',
  );

  const hook = path.join(target, 'hooks/pre-receive');
  fs.writeFileSync(hook, '#!/bin/sh\nexit 1\n', { mode: 0o755 });
  assert.notEqual(sync().status, 0);
  assert.equal(refs(target), synced);
  fs.unlinkSync(hook);
  const retry = sync();
  assert.equal(retry.status, 0, retry.stderr);
  assert.doesNotMatch(refs(target), /v2\.0\.0/);
  assert.equal(
    git('-C', target, 'rev-parse', 'develop'),
    git('-C', source, 'rev-parse', 'develop'),
  );
});
