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
