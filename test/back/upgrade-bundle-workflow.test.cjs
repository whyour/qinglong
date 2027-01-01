const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const yaml = require('js-yaml');

const workflow = yaml.load(
  fs.readFileSync('.github/workflows/build-docker-image.yml', 'utf8'),
);

test('shared server runtime changes trigger the image and upgrade verification workflow', () => {
  const paths = workflow.on.push.paths;
  assert.ok(
    paths.indexOf('cli/src/internal/maintenance/nodeRuntime.cjs') >
      paths.indexOf('!cli/**'),
  );
});
// These conditions use GitHub's boolean operators and format(), which have the
// same semantics for the boolean/string contexts exercised here.
const evaluate = (expression, github, inputs = {}) => {
  const run = (code) =>
    vm.runInNewContext(code, {
      github: { run_id: '100', run_attempt: '1', ...github },
      inputs,
      startsWith: (value, prefix) => value.startsWith(prefix),
      format: (template, ...values) =>
        template.replace(/\{(\d+)\}/g, (_, i) => values[i]),
    });
  const exact = expression.match(/^\$\{\{([\s\S]*?)\}\}$/);
  return exact
    ? run(exact[1])
    : expression.replace(/\$\{\{([\s\S]*?)\}\}/g, (_, code) =>
        String(run(code)),
      );
};

test('both channels automatically build bundles, with static-only and Git-tag runs excluded', () => {
  const cases = [
    ['push', 'refs/heads/develop', {}, true],
    ['push', 'refs/heads/codex/rust-develop-promotion', {}, true],
    [
      'workflow_dispatch',
      'refs/heads/codex/rust-develop-promotion',
      { rust_preview_run: '42' },
      false,
    ],
    ['workflow_dispatch', 'refs/heads/develop', {}, true],
    [
      'workflow_dispatch',
      'refs/heads/develop',
      { static_sync_only: true },
      false,
    ],
    ['push', 'refs/heads/master', {}, true],
    ['workflow_dispatch', 'refs/heads/master', {}, true],
    [
      'workflow_dispatch',
      'refs/heads/master',
      { static_sync_only: true },
      false,
    ],
    ['push', 'refs/tags/v2.24.0', {}, false],
    ['workflow_dispatch', 'refs/tags/v2.24.0', {}, false],
  ];
  for (const name of ['build'])
    for (const [event_name, ref, inputs, expected] of cases)
      assert.equal(
        Boolean(evaluate(workflow.jobs[name].if, { event_name, ref }, inputs)),
        expected,
        `${name}: ${event_name} ${ref} ${JSON.stringify(inputs)}`,
      );
  assert.equal(
    workflow.jobs.build.uses,
    './.github/workflows/rust-candidate.yml',
  );
});

test('development image and bundle publication serialize separately from production and static-only runs', () => {
  const group = (event_name, ref, inputs = {}, run_id = '100') =>
    evaluate(workflow.concurrency.group, { event_name, ref, run_id }, inputs);
  const master = group('push', 'refs/heads/master');
  const development = group('push', 'refs/heads/develop');
  assert.equal(
    development,
    group('workflow_dispatch', 'refs/heads/develop', {}, '101'),
  );
  assert.equal(master, group('push', 'refs/heads/master', {}, '101'));
  assert.notEqual(master, development);
  assert.notEqual(
    development,
    group('workflow_dispatch', 'refs/heads/develop', {
      static_sync_only: true,
    }),
  );
  assert.notEqual(
    group('push', 'refs/tags/v2.24.0'),
    group('push', 'refs/tags/v2.24.0', {}, '101'),
  );
  assert.equal(workflow.concurrency['cancel-in-progress'], false);
});

test('bundle targets exactly match the source image platforms and publisher requirements', () => {
  const targets = require('../../deploy/docker/targets.json').include;
  assert.equal(targets.length, 11);
  assert.equal(new Set(targets.map((t) => t.platform + '-' + t.libc)).size, 11);
  const { platforms } = require('../../scripts/publish-upgrade-bundles.cjs');
  assert.deepEqual(
    targets.map((t) => `linux-${t.name}`).sort(),
    [...platforms].sort(),
  );
  assert.ok(platforms.includes('linux-armv6-musl'));
  assert.ok(!platforms.includes('linux-armv6-glibc'));
});

test('each official platform exports a matching native executable and probes it in the image by digest', () => {
  const job = yaml.load(
    fs.readFileSync('.github/workflows/rust-candidate.yml', 'utf8'),
  ).jobs.images;
  const cpu = {
    x64: 'x86_64',
    armv6: 'arm',
    armv7: 'armv7',
    arm64: 'aarch64',
    ia32: 'i686',
    s390x: 's390x',
    ppc64: 'powerpc64le',
  };
  for (const { rust, name, libc } of require('../../deploy/docker/targets.json')
    .include) {
    const arch = name.split('-')[0];
    const abi =
      libc === 'glibc'
        ? 'gnu'
        : arch.startsWith('armv')
        ? 'musleabihf'
        : 'musl';
    assert.equal(rust, `${cpu[arch]}-unknown-linux-${abi}`);
  }
  const build = job.steps.find((s) => s.env?.RUST_TARGET);
  assert.equal(build.env.QL_RUST_SOURCE_COMMIT, '${{ github.sha }}');
  assert.equal(build.env.RUST_TARGET, '${{ matrix.rust }}');
  assert.match(
    build.run,
    /check-linux-targets\.py --export "\$RUNNER_TEMP\/native" "\$RUST_TARGET"/,
  );
  const pack = job.steps.find((s) => s.env?.BUILDX_NO_DEFAULT_ATTESTATIONS);
  assert.match(pack.run, /docker buildx bake .* candidate upgrade/);
  assert.match(pack.run, /docker buildx bake .* python311/);
  assert.match(pack.run, /verify-image-migration.sh/);
  assert.match(pack.run, /verify-legacy.py .* --direct/);
  assert.match(
    fs.readFileSync('deploy/docker/Dockerfile', 'utf8'),
    /FROM panel AS pack/,
  );
  assert.doesNotMatch(pack.run, /rollback\.tar|build:back|docker push/);
});
