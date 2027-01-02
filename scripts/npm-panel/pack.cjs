// Turn the exact CI upgrade archive into an offline, platform-specific npm
// candidate. No npm registry, dependency resolution or release credentials.
const fs = require('node:fs');
const path = require('node:path');
const { execFileSync } = require('node:child_process');
const { createHash } = require('node:crypto');
const root = path.resolve(__dirname, '../..');

const assert = require('node:assert/strict');
const targets = require('../../deploy/docker/targets.json')
  .include.map(({ name }) => 'linux-' + name)
  .sort();

// Bind every supported platform to the actual, immutable master assets. The
// rolling latest.json must never determine what an older npm version installs.
function registryPins(file, directory, commit, version) {
  const index = JSON.parse(fs.readFileSync(file));
  assert.equal(index.channel, 'master');
  assert.equal(index.version, version);
  assert.equal(version, require('../../package.json').version);
  assert.match(version, /^\d+\.\d+\.\d+(?:-rc\.(?:0|[1-9]\d*))?$/);
  assert.equal(index.sourceCommit, commit);
  assert.match(index.buildId, /^\d+-\d+$/);
  assert.deepEqual(Object.keys(index.packages).sort(), targets);
  const platforms = {};
  for (const target of targets) {
    const { url, size, sha256, rustUpgrade } = index.packages[target];
    const base = 'qinglong-' + commit + '-' + target;
    assert.equal(
      url,
      'https://github.com/whyour/qinglong/releases/download/upgrade-rust-v' +
        version +
        '/' +
        base +
        '-' +
        index.buildId +
        '.tar.gz',
    );
    const archive = path.join(directory, base + '.tar.gz');
    assert.equal(fs.statSync(archive).size, size);
    assert.ok(size > 0 && size <= 512 * 1024 ** 2);
    assert.equal(
      createHash('sha256').update(fs.readFileSync(archive)).digest('hex'),
      sha256,
    );
    assert.equal(rustUpgrade.target, target);
    assert.equal(rustUpgrade.sourceCommit, commit);
    assert.match(rustUpgrade.backendSha256, /^[a-f0-9]{64}$/);
    platforms[target] = {
      url,
      size,
      sha256,
      backendSha256: rustUpgrade.backendSha256,
    };
  }
  return platforms;
}

function packNative(archive, expected, output, index) {
  if (!archive || !/^[a-f0-9]{64}$/.test(expected) || !output) {
    throw Error(
      'Usage: node scripts/npm-panel/pack.cjs ARCHIVE PINNED_SHA256 OUTPUT',
    );
  }
  const record = JSON.parse(fs.readFileSync(archive + '.json'));
  const { target, sourceCommit, version, rustUpgrade } = record;
  if (
    record.format !== 2 ||
    !/^linux-[a-z0-9]+-(glibc|musl)$/.test(target) ||
    !/^[a-f0-9]{40}$/.test(sourceCommit) ||
    !/^\d+\.\d+\.\d+(?:-[\w.-]+)?$/.test(version) ||
    record.filename !== path.basename(archive) ||
    record.sha256 !== expected ||
    record.size !== fs.statSync(archive).size ||
    record.size > 512 * 1024 ** 2 ||
    rustUpgrade?.format !== 1 ||
    rustUpgrade.sourceCommit !== sourceCommit ||
    rustUpgrade.target !== target ||
    !/^[a-f0-9]{64}$/.test(rustUpgrade.backendSha256)
  )
    throw Error('Invalid Rust upgrade record or pin');
  const dir = path.resolve(output);
  fs.mkdirSync(dir, { recursive: true });
  const stage = fs.mkdtempSync(path.join(dir, '.npm-panel-'));
  try {
    const copy = (from, to) => fs.copyFileSync(from, path.join(stage, to));
    if (!index) copy(archive, 'panel.tar.gz');
    if (
      !index &&
      createHash('sha256')
        .update(fs.readFileSync(path.join(stage, 'panel.tar.gz')))
        .digest('hex') !== expected
    )
      throw Error('Wrong upgrade archive digest');
    const name = '@whyour/qinglong';
    const metadata = {
      name,
      version:
        version +
        (version.includes('-') ? '.' : '-') +
        'rust.g' +
        sourceCommit.slice(0, 12) +
        '.' +
        target,
      private: true,
      license: 'Apache-2.0',
      os: ['linux'],
      engines: { node: '>=20.18.1' },
      bin: {
        qinglong: 'shell/start.sh',
        ql: 'shell/update.sh',
        task: 'shell/task.sh',
      },
      scripts: {
        postinstall: 'node install.cjs',
        start: 'bash shell/start.sh',
        'start:simple': 'bash shell/start.sh',
      },
      qinglong: {
        target,
        version,
        sourceCommit,
        sha256: expected,
        backendSha256: rustUpgrade.backendSha256,
      },
    };
    if (index) {
      // Ordinary experimental pushes always produce private test archives.
      const stable =
        !version.includes('-') &&
        process.env.GITHUB_EVENT_NAME === 'push' &&
        process.env.GITHUB_REF === 'refs/heads/master';
      const rc =
        /^\d+\.\d+\.\d+-rc\.(0|[1-9]\d*)$/.test(version) &&
        process.env.GITHUB_EVENT_NAME === 'workflow_dispatch' &&
        process.env.GITHUB_REF === 'refs/heads/codex/rust-' + version &&
        process.env.QL_PUBLISH_RC === 'true' &&
        process.env.GITHUB_SHA === sourceCommit;
      if (process.env.GITHUB_REPOSITORY === 'whyour/qinglong' && (stable || rc))
        delete metadata.private;
      metadata.version = version;
      metadata.repository = require('../../package.json').repository;
      metadata.description = require('../../package.json').description;
      metadata.qinglong = {
        version,
        sourceCommit,
        platforms: registryPins(
          index,
          path.dirname(archive),
          sourceCommit,
          version,
        ),
      };
      copy(path.join(root, 'README-NODE.md'), 'README.md');
    }
    fs.writeFileSync(
      path.join(stage, 'package.json'),
      JSON.stringify(metadata, null, 2) + '\n',
    );
    for (const file of [
      'LICENSE',
      '.env.example',
      'shell/install-package.cjs',
      'server/tools/legacy-node-entry.py',
      'cli/dist/internal/maintenance/platformBundle.cjs',
    ]) {
      copy(path.join(root, file), path.basename(file));
    }
    for (const file of [
      'install.cjs',
      'download.cjs',
      'switch.py',
      'launch.sh',
      'environment.cjs',
    ])
      copy(path.join(__dirname, file), file);
    fs.mkdirSync(path.join(stage, 'shell'));
    for (const [command, bin] of Object.entries(metadata.bin)) {
      fs.writeFileSync(
        path.join(stage, bin),
        '#!/usr/bin/env bash\nexec bash "$(dirname "$(readlink -f "$0")")/../launch.sh" ' +
          command +
          ' "$@"\n',
        { mode: 0o755 },
      );
    }
    const filename = execFileSync(
      'npm',
      [
        'pack',
        '--offline',
        '--ignore-scripts',
        '--silent',
        '--pack-destination',
        dir,
      ],
      { cwd: stage, encoding: 'utf8' },
    ).trim();
    console.log(path.join(dir, filename));
  } finally {
    fs.rmSync(stage, { recursive: true, force: true });
  }
}
packNative(...process.argv.slice(2));
