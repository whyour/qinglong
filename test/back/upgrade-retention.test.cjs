const test = require('node:test');
const assert = require('node:assert/strict');
const { createHash } = require('node:crypto');
const {
  retentionPlan,
  pruneRolling,
} = require('../../scripts/upgrade-retention.cjs');
const platforms = require('../../deploy/docker/targets.json').include.map(
  (t) => 'linux-' + t.name,
);
const hour = 3600000;
const start = Date.UTC(2026, 1, 1);
const digest = 'a'.repeat(64);

function fixture(channel = 'rust', count = 4) {
  const tag =
    channel === 'rust' ? 'upgrade-rust-preview' : 'upgrade-rust-' + channel;
  const assets = [];
  const release = {
    id: 90,
    tag_name: tag,
    prerelease: true,
    draft: false,
    assets,
  };
  const records = [];
  function add(name, time) {
    const entry = {
      id: assets.length + 1,
      name,
      state: 'uploaded',
      size: 42,
      created_at: new Date(time).toISOString(),
      updated_at: new Date(time).toISOString(),
      digest: 'sha256:' + digest,
    };
    assets.push(entry);
    return {
      url: `https://github.com/whyour/qinglong/releases/download/${tag}/${name}`,
      size: 42,
      sha256: digest,
    };
  }
  for (let n = 1; n <= count; n++) {
    const time = start - (count - n) * hour;
    const buildId = n + '-1',
      sourceCommit = 'b'.repeat(40);
    const packages = {};
    for (const p of platforms) {
      const file = `qinglong-${sourceCommit}-${p}-${buildId}.tar.gz`;
      packages[p] = add(file, time);
      add(file + '.json', time);
    }
    const installer = add('install-bundle-' + buildId + '.cjs', time);
    records.push({ channel, buildId, sourceCommit, packages, installer });
  }
  add('latest.json', start);
  function publish(n, time) {
    const pointer = assets.at(-1);
    const index = records[n - 1];
    pointer.id++;
    pointer.updated_at = new Date(time).toISOString();
    pointer.digest =
      'sha256:' +
      createHash('sha256')
        .update(JSON.stringify(index) + '\n')
        .digest('hex');
    return index;
  }
  return { release, index: publish(count, start), publish };
}

for (const channel of ['rust', 'develop'])
  test(
    channel + ' keeps two full builds and waits 48 hours from supersession',
    () => {
      const { release, index } = fixture(channel);
      const plan = (ms) =>
        retentionPlan(release, index, platforms, release, start + ms);
      assert.deepEqual(plan(48 * hour - 1).expired, []);
      const result = plan(48 * hour);
      assert.deepEqual(
        result.expired.map((g) => g.build),
        ['2-1', '1-1'],
      );
      const removed = [];
      pruneRolling(
        result,
        () => release,
        () => true,
        (id) => removed.push(id),
      );
      assert.deepEqual(
        removed.sort((a, b) => a - b),
        Array.from({ length: 46 }, (_, i) => i + 1),
      );
    },
  );

test('old bytes reactivated then replaced receive a fresh grace period across publications', () => {
  const { release, publish } = fixture();
  let previous = structuredClone(release);
  for (const [n, hours] of [
    [1, 50],
    [4, 51],
    [3, 52],
    [3, 98],
  ]) {
    const index = publish(n, start + hours * hour);
    const plan = retentionPlan(
      release,
      index,
      platforms,
      previous,
      start + hours * hour,
    );
    assert.ok(!plan.expired.some((g) => g.build === '1-1'));
    release.body = plan.note;
    previous = structuredClone(release);
  }
  const index = publish(3, start + 99 * hour);
  assert.ok(
    retentionPlan(
      release,
      index,
      platforms,
      previous,
      start + 99 * hour,
    ).expired.some((g) => g.build === '1-1'),
  );
});

test('ignore incomplete, unknown and freshly changed files', () => {
  const { release, index } = fixture();
  release.assets.shift();
  release.assets[25].updated_at = new Date(start + hour).toISOString();
  release.assets.push({ ...release.assets[0], id: 500, name: 'user-note' });
  assert.deepEqual(
    retentionPlan(release, index, platforms, release, start + 48 * hour)
      .expired,
    [],
  );
});

test('no deletion for production, draft, invalid or unverified live pointers', () => {
  const { release, index } = fixture();
  for (const patch of [
    { tag_name: 'upgrade-rust-master' },
    { tag_name: 'upgrade-rust-v2.26.0' },
    { draft: true },
    { prerelease: false },
  ])
    assert.equal(
      retentionPlan({ ...release, ...patch }, index, platforms),
      null,
    );
  assert.equal(
    retentionPlan(release, { ...index, channel: 'master' }, platforms),
    null,
  );
  assert.equal(
    retentionPlan(release, { ...index, buildId: '2-1' }, platforms),
    null,
  );
  release.assets.at(-2).digest = 'sha256:' + 'c'.repeat(64);
  assert.equal(retentionPlan(release, index, platforms), null);
});

test('cap each pass and stop if a ref, pointer or deletion candidate changes', () => {
  const { release, index } = fixture('rust', 7);
  const plan = retentionPlan(
    release,
    index,
    platforms,
    release,
    start + 48 * hour,
  );
  const removed = [];
  const fresh = structuredClone(release);
  const run = (current = true) =>
    pruneRolling(
      plan,
      () => fresh,
      () => current,
      (id) => removed.push(id),
    );
  run(false);
  fresh.assets.at(-1).id++;
  run();
  fresh.assets.at(-1).id--;
  fresh.assets[46].id++;
  run();
  assert.equal(removed.length, 0);
  fresh.assets[46].id--;
  run();
  assert.equal(removed.length, 69);
});
