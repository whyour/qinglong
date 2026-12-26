const assert = require('node:assert/strict');
const { execFileSync, spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');
const yaml = require('js-yaml');

const workflow = yaml.load(
  fs.readFileSync('.github/workflows/sync-source-mirrors.yml', 'utf8'),
);
const step = workflow.jobs.gitlab.steps[0];

test('source mirroring includes CLI-only pushes and runs independently of publication', () => {
  assert.deepEqual(workflow.on.push, {
    branches: ['develop', 'master', 'rust'],
    tags: ['v*'],
  });
  assert.equal(
    workflow.on.workflow_dispatch.inputs.version_tag.required,
    false,
  );
  assert.equal(step.env.MIRROR_SSH_KEY, '${{ secrets.GITLAB_SSH_PK }}');
  assert.match(workflow.jobs.gitlab.if, /!github\.event\.deleted/);
  assert.deepEqual(Object.keys(workflow.jobs), ['gitlab', 'gitee', 'audit']);
  assert.equal(workflow.jobs.gitlab.steps.length, 1);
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
    SOURCE_BRANCH: 'develop',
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
  git('-C', source, 'branch', 'rust');
  const preview = sync({
    GITHUB_EVENT_NAME: 'push',
    GITHUB_REF: 'refs/heads/rust',
  });
  assert.equal(preview.status, 0, preview.stderr);
  assert.equal(
    git('-C', target, 'rev-parse', 'refs/heads/rust'),
    git('-C', source, 'rev-parse', 'refs/heads/rust'),
  );
  const before = refs(target);
  for (const vars of [
    { MIRROR_SSH_KEY: '' },
    { SOURCE_BRANCH: 'invalid' },
    { VERSION_TAG: 'v1:refs/heads/other' },
    { VERSION_TAG: 'v404' },
  ]) {
    assert.notEqual(sync(vars).status, 0);
    assert.equal(refs(target), before);
  }
  const manual = sync({ VERSION_TAG: 'v1.0.0' });
  assert.equal(manual.status, 0, manual.stderr);
  assert.equal(refs(target), before, 'default manual sync leaves master alone');
  const master = sync({ SOURCE_BRANCH: 'master' });
  assert.equal(master.status, 0, master.stderr);
  assert.equal(refs(target), refs(source));

  const gitee = workflow.jobs.gitee.steps.at(-1);
  const checkGitee = (vars = {}) =>
    spawnSync('bash', ['-c', gitee.run], {
      env: {
        ...env,
        ...vars,
        QL_MIRROR_WAIT_SECONDS: '2',
        QL_MIRROR_QUERY_TIMEOUT: '1',
        QL_MIRROR_POLL_INTERVAL: '1',
      },
      encoding: 'utf8',
    });
  git(
    'config',
    '--global',
    '--add',
    'url.' + target + '.insteadOf',
    'https://gitee.com/whyour/qinglong.git',
  );
  for (const vars of [
    { VERSION_TAG: 'v1.0.0' },
    {
      GITHUB_EVENT_NAME: 'push',
      GITHUB_REF_NAME: 'master',
      GITHUB_REF_TYPE: 'branch',
    },
    {
      GITHUB_EVENT_NAME: 'push',
      GITHUB_REF_NAME: 'v1.0.0',
      GITHUB_REF_TYPE: 'tag',
    },
  ]) {
    const result = checkGitee(vars);
    assert.equal(result.status, 0, result.stderr + result.stdout);
    if (vars.VERSION_TAG) {
      assert.match(result.stdout, /refs\/heads\/develop/);
      assert.match(result.stdout, /refs\/tags\/v1\.0\.0/);
    }
  }
  assert.notEqual(checkGitee({ VERSION_TAG: 'v1:refs/heads/other' }).status, 0);
  const audit = () =>
    spawnSync('bash', ['-c', workflow.jobs.audit.steps[0].run], {
      env: { ...env, MIRROR_HOST: 'gitee.com' },
      cwd: dir,
      encoding: 'utf8',
    });
  assert.equal(audit().status, 0);
  const synced = refs(target);
  git('-C', source, 'commit', '--allow-empty', '-m', 'next');
  git('-C', source, 'tag', 'v2.0.0');
  git('-C', source, 'tag', '-f', 'v1.0.0');
  const drift = audit();
  assert.equal(drift.status, 1);
  assert.match(drift.stdout, /refs\/tags\/v1\.0\.0/);
  assert.match(drift.stdout, /refs\/tags\/v2\.0\.0/);
  assert.match(drift.stdout, /refs\/heads\/develop/);
  assert.equal(checkGitee().status, 1);
  assert.equal(refs(target), synced);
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

test('Gitee source verification is independent and daily audits are read-only', () => {
  const { gitlab, gitee, audit } = workflow.jobs;
  assert.equal(workflow.on.workflow_dispatch.inputs.branch.default, 'develop');
  assert.equal(workflow.on.workflow_dispatch.inputs.audit_only.default, false);
  assert.deepEqual(workflow.on.schedule, [{ cron: '23 19 * * *' }]);
  for (const job of [gitlab, gitee]) {
    assert.equal(job.needs, undefined);
    assert.match(
      job.if,
      /github.event_name != 'schedule' && !inputs.audit_only && !github.event.deleted/,
    );
    assert.equal(job['continue-on-error'], undefined);
  }
  assert.deepEqual(gitee.permissions, { contents: 'write' });
  assert.equal(gitee.steps[0].with['persist-credentials'], false);
  const verify = gitee.steps.at(-1);
  assert.equal(verify.env.GH_TOKEN, '${{ github.token }}');
  assert.equal(verify.env.QL_MIRROR_NOTIFY_ON_START, 'false');
  assert.equal(verify.env.QL_MIRROR_NOTIFY_REPO, 'whyour/qinglong');
  assert.doesNotMatch(
    JSON.stringify(gitee),
    /secrets\.|git push|git@gitee|qinglong-static/,
  );
  assert.deepEqual(workflow.permissions, { contents: 'read' });
  assert.equal(audit.permissions, undefined);
  assert.match(
    audit.if,
    /github.event_name == 'schedule' \|\| inputs.audit_only/,
  );
  assert.deepEqual(audit.strategy.matrix.host, ['gitlab.com', 'gitee.com']);
  assert.equal(audit.strategy['fail-fast'], false);
  assert.doesNotMatch(
    JSON.stringify(audit),
    /secrets\.|git push|GH_TOKEN|notify|checkout/,
  );
  const docker = yaml.load(
    fs.readFileSync('.github/workflows/build-docker-image.yml', 'utf8'),
  );
  for (const file of [
    '.github/workflows/sync-source-mirrors.yml',
    'test/back/source-mirrors.test.cjs',
  ]) {
    assert.ok(docker.on.push.paths.includes('!' + file));
  }
});
