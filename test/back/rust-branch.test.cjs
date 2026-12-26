const assert = require('node:assert/strict');
const fs = require('node:fs');
const test = require('node:test');
const vm = require('node:vm');
const yaml = require('js-yaml');

const workflow = yaml.load(
  fs.readFileSync('.github/workflows/rust-branch.yml', 'utf8'),
);

test('only the rust branch can publish the four verified preview images', () => {
  assert.deepEqual(workflow.on, { push: { branches: ['rust'] } });
  assert.equal(
    workflow.jobs.build.uses,
    './.github/workflows/rust-candidate.yml',
  );
  const job = workflow.jobs['publish-images'];
  assert.equal(job.needs, 'build');
  assert.equal(job.permissions.contents, 'read');
  assert.equal(job.concurrency.group, 'rust-preview-tags');
  for (const ref of [
    'refs/heads/rust',
    'refs/heads/develop',
    'refs/heads/master',
    'refs/tags/rust',
    'refs/heads/rust-test',
  ]) {
    for (const event_name of ['push', 'pull_request', 'workflow_dispatch']) {
      for (const repository of ['whyour/qinglong', 'fork/qinglong']) {
        const github = {
          ref,
          event_name,
          repository,
          event: { deleted: false },
        };
        assert.equal(
          vm.runInNewContext(job.if, { github }),
          ref === 'refs/heads/rust' &&
            event_name === 'push' &&
            repository === 'whyour/qinglong',
        );
      }
    }
  }
  assert.ok(
    job.steps
      .at(-2)
      .run.includes(
        'cmp release-inventory.json verified/release-inventory.json',
      ),
  );
  const publish = job.steps.at(-1).run;
  assert.match(
    publish,
    /develop:rust develop-311:rust-311 debian-dev:debian-rust debian-dev-311:debian-rust-311;/,
  );
  assert.match(publish, /skopeo copy .* --all /);
  assert.ok(publish.includes('cmp "$work/index" "$work/remote"'));
  assert.ok(publish.includes('git/ref/heads/rust'));
  assert.doesNotMatch(
    JSON.stringify(job),
    /run-id|npm publish|release-images\.sh publish/,
  );
});

test('the native preview waits for verified images and only writes the dedicated Rust channel', () => {
  const job = workflow.jobs['publish-preview'];
  assert.equal(job.needs, 'publish-images');
  assert.equal(job.if, workflow.jobs['publish-images'].if);
  assert.equal(job.permissions.contents, 'write');
  assert.ok(job.steps.at(-2).run.endsWith('indexes/current rust'));
  const script = job.steps.at(-1).run;
  assert.ok(script.includes('git/ref/heads/rust'));
  assert.ok(
    script.includes(
      'publish-upgrade-bundles.cjs upgrades "$GITHUB_SHA" "$GITHUB_REPOSITORY" rust',
    ),
  );
  assert.ok(script.includes('gh release download upgrade-rust-preview'));
  assert.ok(
    script.includes('cmp indexes/current/rust.json published/latest.json'),
  );
  assert.doesNotMatch(script, /develop|master|--force|npm publish/);
});

test('select the prior complete rust run, never inject preview artifacts into develop or master', (t) => {
  const { spawnSync } = require('node:child_process');
  const os = require('node:os');
  const path = require('node:path');
  if (spawnSync('jq', ['--version']).status !== 0)
    return t.skip('CI baseline selection needs jq');
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'ql-rust-baseline-'));
  t.after(() => fs.rmSync(temp, { recursive: true, force: true }));
  const repository = { full_name: 'whyour/qinglong' };
  const commit = 'a'.repeat(40);
  const targets = require('../../docker/targets.json');
  const run = {
    head_sha: commit,
    head_branch: 'rust',
    path: '.github/workflows/rust-branch.yml',
    event: 'push',
    conclusion: 'success',
    repository,
    head_repository: repository,
    run_attempt: 1,
  };
  const runs = [
    { ...run, id: 104, head_repository: { full_name: 'other/repo' } },
    { ...run, id: 103, head_sha: 'b'.repeat(40) },
    { ...run, id: 102 },
    { ...run, id: 101 },
  ];
  const save = (file, data) =>
    fs.writeFileSync(path.join(temp, file), JSON.stringify(data));
  save('list', { workflow_runs: runs });
  const artifacts = [
    ...targets.include.map((t) => 'baseline-' + t.name),
    'release-inventory',
  ].map((p) => ({
    name: p + '-' + commit,
    expired: false,
    expires_at: '2099-01-01T00:00:00Z',
    size_in_bytes: 128,
    workflow_run: { head_sha: commit },
  }));
  const promotion = {
    ...run,
    id: 51402976415,
    head_branch: 'codex/rust-develop-promotion',
    path: '.github/workflows/build-docker-image.yml',
  };
  save('run' + promotion.id, promotion);
  save('assets' + promotion.id, { artifacts });
  for (const item of runs) {
    save('run' + item.id, item);
    save('assets' + item.id, {
      artifacts: item.id === 102 ? artifacts.slice(1) : artifacts,
    });
  }
  fs.writeFileSync(
    path.join(temp, 'gh'),
    [
      '#!/bin/bash',
      'set -eu',
      'case "$*" in',
      '  *" -X GET "*) cat "$FIXTURE/list" ;;',
      '  *"/artifacts?"*) id=${2%/artifacts*};cat "$FIXTURE/assets${id##*/}" ;;',
      '  *) cat "$FIXTURE/run${2##*/}" ;;',
      'esac',
    ].join('\n'),
    { mode: 0o700 },
  );
  for (const branch of ['rust', 'develop', 'master']) {
    const output = path.join(temp, branch);
    const p = spawnSync('bash', ['docker/select-baseline.sh'], {
      encoding: 'utf8',
      env: {
        PATH: temp + ':' + process.env.PATH,
        FIXTURE: temp,
        GITHUB_EVENT_NAME: 'push',
        GITHUB_REF_NAME: branch,
        GITHUB_SHA: 'b'.repeat(40),
        GITHUB_REPOSITORY: repository.full_name,
        GITHUB_RUN_ID: '200',
        QL_BASELINE_RUN: branch === 'rust' ? '199' : '101',
        TARGETS: JSON.stringify(targets),
        GITHUB_OUTPUT: output,
      },
    });
    if (branch === 'rust') {
      assert.equal(p.status, 0, p.stderr);
      assert.equal(
        fs.readFileSync(output, 'utf8'),
        'run=101\nsha=' + commit + '\nbuild=101-1\nprefix=baseline\n',
      );
    } else {
      assert.notEqual(p.status, 0);
      assert.match(p.stdout, /No complete, successful Rust baseline/);
      assert.equal(fs.existsSync(output), false);
      const production = () =>
        spawnSync('bash', ['docker/select-baseline.sh'], {
          encoding: 'utf8',
          env: {
            PATH: temp + ':' + process.env.PATH,
            FIXTURE: temp,
            GITHUB_EVENT_NAME: 'push',
            GITHUB_REF_NAME: branch,
            GITHUB_SHA: 'b'.repeat(40),
            GITHUB_REPOSITORY: repository.full_name,
            GITHUB_RUN_ID: String(promotion.id + 1),
            TARGETS: JSON.stringify(targets),
            GITHUB_OUTPUT: output,
          },
        });
      const selected = production();
      assert.equal(selected.status, 0, selected.stderr);
      assert.match(selected.stdout, /from 51402976415 \(baseline\)/);
      const almostExpired = artifacts.map((a, i) =>
        i
          ? a
          : {
              ...a,
              expires_at:
                new Date(Date.now() + 60000).toISOString().split('.')[0] + 'Z',
            },
      );
      save('assets' + promotion.id, { artifacts: almostExpired });
      assert.match(
        production().stdout,
        /No complete, successful Rust baseline/,
      );
      save('assets' + promotion.id, { artifacts });
    }
  }
});
