const { createHash } = require('node:crypto');

const grace = 48 * 60 * 60 * 1000;
const archive =
  /^qinglong-([a-f0-9]{40})-(linux-[\w-]+)-(\d+-\d+)\.tar\.gz(?:\.json)?$/;
const installer = /^install-bundle-(\d+-\d+)\.cjs$/;

function usable(asset) {
  return (
    asset?.state === 'uploaded' &&
    Number.isSafeInteger(asset.id) &&
    asset.id > 0 &&
    asset.size > 0 &&
    /^sha256:[a-f0-9]{64}$/.test(asset.digest) &&
    Number.isFinite(Date.parse(asset.created_at)) &&
    Number.isFinite(Date.parse(asset.updated_at))
  );
}

// Remember when a build was first observed off-channel. Re-publishing old
// bytes must reset their grace period even when no files were uploaded.
function retentionPlan(
  release,
  index,
  platforms,
  previous = release,
  now = Date.now(),
) {
  const tag =
    index.channel === 'rust'
      ? 'upgrade-rust-preview'
      : index.channel === 'develop'
      ? 'upgrade-rust-develop'
      : null;
  if (
    !tag ||
    release?.tag_name !== tag ||
    release.draft !== false ||
    release.prerelease !== true ||
    !Number.isSafeInteger(release.id)
  )
    return null;
  const files = new Map(release.assets.map((a) => [a.name, a]));
  const pointer = files.get('latest.json');
  if (
    files.size !== release.assets.length ||
    !usable(pointer) ||
    pointer.digest !==
      'sha256:' +
        createHash('sha256')
          .update(JSON.stringify(index) + '\n')
          .digest('hex')
  )
    return null;

  const groups = new Map();
  for (const file of files.values()) {
    const match = archive.exec(file.name);
    const build = match?.[3] ?? installer.exec(file.name)?.[1];
    if (!build) continue;
    if (!groups.has(build))
      groups.set(build, { files: [], commits: new Set() });
    const group = groups.get(build);
    group.files.push(file);
    if (match) group.commits.add(match[1]);
  }
  const complete = [];
  for (const [build, group] of groups) {
    if (
      group.commits.size !== 1 ||
      group.files.length !== platforms.length * 2 + 1 ||
      !group.files.every(usable)
    )
      continue;
    const [commit] = group.commits;
    const names = platforms.map(
      (p) => `qinglong-${commit}-${p}-${build}.tar.gz`,
    );
    if (
      !files.has(`install-bundle-${build}.cjs`) ||
      !names.every((n) => files.has(n) && files.has(n + '.json'))
    )
      continue;
    complete.push({
      build,
      commit,
      files: group.files,
      created: Math.max(...group.files.map((a) => Date.parse(a.created_at))),
      updated: Math.max(...group.files.map((a) => Date.parse(a.updated_at))),
    });
  }
  const current = complete.find((g) => g.build === index.buildId);
  if (
    !current ||
    current.commit !== index.sourceCommit ||
    Object.keys(index.packages).length !== platforms.length
  )
    return null;
  const pinned = (entry, name) =>
    entry?.url?.endsWith('/releases/download/' + tag + '/' + name) &&
    files.get(name).digest === 'sha256:' + entry.sha256 &&
    files.get(name).size === entry.size;
  if (
    !pinned(index.installer, `install-bundle-${current.build}.cjs`) ||
    !platforms.every((p) =>
      pinned(
        index.packages[p],
        `qinglong-${current.commit}-${p}-${current.build}.tar.gz`,
      ),
    )
  )
    return null;

  const marker = previous?.body?.match(/<!-- ql-retention (.+) -->/);
  let state;
  if (marker && previous.id === release.id) {
    try {
      const parsed = JSON.parse(marker[1]);
      if (
        parsed.pointer ===
        previous.assets.find((a) => a.name === 'latest.json')?.id
      )
        state = parsed;
    } catch {
      // Missing or invalid history gives all builds a fresh grace period.
    }
  }
  const older = complete
    .filter((g) => g !== current)
    .sort((a, b) => b.created - a.created);
  const prior =
    state?.active === current.build ? state.previous : state?.active;
  const keep = older.find((g) => g.build === prior) ?? older[0];
  const since = {};
  const expired = [];
  for (const group of older) {
    const first = state?.since?.[group.build];
    since[group.build] = Math.max(
      group.created,
      group.updated,
      Number.isSafeInteger(first) && first > 0 && group.build !== state?.active
        ? first
        : Date.parse(pointer.updated_at),
    );
    if (
      group !== keep &&
      group !== older[0] &&
      now - since[group.build] >= grace
    )
      expired.push(group);
  }
  const history = {
    pointer: pointer.id,
    active: current.build,
    previous: keep?.build,
    since,
  };
  return {
    releaseId: release.id,
    tag,
    pointer,
    expired,
    note: '<!-- ql-retention ' + JSON.stringify(history) + ' -->',
  };
}

// Publication is serialized per channel. Stop on channel drift or a replaced
// asset. Limit each pass to three complete sets for GitHub's write budget.
function pruneRolling(plan, lookup, currentSource, remove) {
  for (const group of plan.expired.slice(-3)) {
    if (!currentSource()) return;
    const fresh = lookup();
    if (
      fresh?.id !== plan.releaseId ||
      fresh.tag_name !== plan.tag ||
      fresh.draft !== false ||
      fresh.prerelease !== true ||
      fresh.assets.find((a) => a.name === 'latest.json')?.id !==
        plan.pointer.id ||
      !group.files.every((file) =>
        fresh.assets.some(
          (a) =>
            a.id === file.id &&
            a.name === file.name &&
            a.digest === file.digest &&
            a.updated_at === file.updated_at,
        ),
      )
    )
      return;
    for (const file of group.files) remove(file.id);
  }
}

module.exports = { retentionPlan, pruneRolling };
