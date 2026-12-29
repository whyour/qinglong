// Turn the exact CI upgrade archive into an offline, platform-specific npm
// candidate. No npm registry, dependency resolution or release credentials.
const fs = require('node:fs');
const path = require('node:path');
const { execFileSync } = require('node:child_process');
const { createHash } = require('node:crypto');
const root = path.resolve(__dirname, '../..');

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
      delete metadata.private;
      metadata.version = version;
      metadata.repository = require('../../package.json').repository;
      metadata.description = require('../../package.json').description;
      metadata.qinglong = {
        version,
        sourceCommit,
        platforms: require('./registry.cjs')(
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
