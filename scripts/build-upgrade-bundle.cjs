const fs = require('node:fs/promises');
const { execFileSync } = require('node:child_process');
const assert = require('node:assert/strict');
const path = require('node:path');
const tar = require('tar/core');
const bundle = require('../cli/src/internal/maintenance/platformBundle.cjs');
const {
  verifyUpgrade,
} = require('../cli/src/internal/maintenance/upgradeArtifacts.cjs');

async function normalizeModes(directory) {
  for (const entry of await fs.readdir(directory, { withFileTypes: true })) {
    const filename = path.join(directory, entry.name);
    if (entry.isDirectory()) {
      await fs.chmod(filename, 0o755);
      await normalizeModes(filename);
    } else if (entry.isFile()) {
      const stat = await fs.stat(filename);
      await fs.chmod(filename, 0o644 | (stat.mode & 0o111));
    }
  }
}

async function checkScriptModules(source) {
  for (const name of [
    'nodemailer',
    'undici',
    'dayjs',
    'lodash',
    'cron-parser',
    'dotenv',
    'uuid',
    'js-yaml',
    'sqlite3',
  ]) {
    const mod = path.join(source, 'node_modules', name);
    await fs.access(path.join(mod, 'package.json'));
    require(mod);
  }
  for (const db of ['ip2region.db', 'ipv6wry.db']) {
    assert.ok(
      (await fs.stat(path.join(source, 'node_modules/ip2region/data', db)))
        .size > 0,
    );
  }
  for (const name of [
    'back',
    'node_modules/sqlite3/vendor',
    'node_modules/sqlite3/src',
    'node_modules/pm2',
    'node_modules/sequelize',
    'node_modules/@grpc',
  ]) {
    await assert.rejects(fs.lstat(path.join(source, name)), { code: 'ENOENT' });
  }
}

// Match the Debian 12 sysroot in check-linux-targets.py. The image
// packaging the files can be newer than both native payloads.
async function minimumGlibc(source, staticRoot) {
  let minor = 36;
  for (const file of [
    path.join(staticRoot, 'build/qinglong-runtime-shadow'),
    path.join(source, 'node_modules/sqlite3/lib/node_sqlite3.node'),
  ]) {
    const elf = await fs.readFile(file);
    assert.equal(elf.readUInt32BE(0), 0x7f454c46);
    const versions = [
      ...elf.toString('latin1').matchAll(/GLIBC_2\.(\d+)(?:\.\d+)?\x00/g),
    ];
    assert.ok(versions.length, 'Missing glibc symbol versions in ' + file);
    for (const match of versions) minor = Math.max(minor, Number(match[1]));
  }
  return '2.' + minor;
}

async function buildBundle(root, output) {
  root = path.resolve(root);
  output = path.resolve(output);
  const target = await bundle.runtimeTarget();
  if (process.platform !== 'linux')
    throw new Error('Release bundles must be built and probed on Linux');
  const build = await verifyUpgrade(root, path.join(root, 'static'));
  assert.equal(build.panel, 'rust');
  await checkScriptModules(root);
  await fs.mkdir(output, { recursive: true });
  const workspace = await fs.mkdtemp(path.join(output, '.bundle-'));
  try {
    const payload = path.join(workspace, 'qinglong');
    const source = path.join(payload, 'source'),
      staticRoot = path.join(payload, 'static');
    await fs.mkdir(source, { recursive: true });
    // Never include the mutable volume, the Python prefix, repo or a second ELF.
    for (const name of [
      'shell',
      'sample',
      'tsconfig.json',
      'package.json',
      'pnpm-lock.yaml',
      'version.yaml',
      'LICENSE',
    ]) {
      await fs.cp(path.join(root, name), path.join(source, name), {
        recursive: true,
        verbatimSymlinks: true,
      });
    }
    await fs.cp(
      path.join(root, 'node_modules'),
      path.join(source, 'node_modules'),
      { recursive: true, verbatimSymlinks: true },
    );
    await fs.cp(path.join(root, 'static'), staticRoot, {
      recursive: true,
      verbatimSymlinks: true,
    });
    await normalizeModes(source);
    await normalizeModes(staticRoot);
    const manifest = {
      format: 2,
      panel: 'rust',
      sourceCommit: build.sourceCommit,
      version: JSON.parse(
        await fs.readFile(path.join(root, 'package.json'), 'utf8'),
      ).version,
      lockfileSha256: build.lockfileSha256,
      target: {
        platform: target.platform,
        arch: target.arch,
        libc: target.libc,
        libcMinimum:
          target.libc === 'glibc'
            ? await minimumGlibc(source, staticRoot)
            : target.libcVersion,
        endianness: target.endianness,
        armFloatAbi: target.armFloatAbi,
      },
      nodeMinimum: '20.18.1',
      nodeApi: 6,
      files: await bundle.inventory({ source, static: staticRoot }),
    };
    await fs.writeFile(
      path.join(payload, 'bundle.json'),
      JSON.stringify(manifest),
    );
    console.log('Bundle inventory verified; writing archive');
    const filename = `qinglong-${build.sourceCommit}-${bundle.targetKey(
      target,
    )}.tar.gz`;
    await tar.create(
      {
        fs,
        gzip: true,
        portable: true,
        noMtime: true,
        cwd: workspace,
        file: path.join(output, filename),
      },
      ['qinglong'],
    );
    // Verify the bytes users receive, not just the pre-archive build directory.
    const roundtrip = path.join(workspace, 'roundtrip');
    await fs.mkdir(roundtrip);
    console.log('Verifying archived paths, permissions and checksums');
    await bundle.extractArchive(path.join(output, filename), roundtrip);
    const extracted = {
      source: path.join(roundtrip, 'qinglong/source'),
      static: path.join(roundtrip, 'qinglong/static'),
    };
    await bundle.verifyPayload(extracted, manifest, target);
    const archived = await verifyUpgrade(extracted.source, extracted.static);
    let rustUpgrade;
    const native = 'build/qinglong-runtime-shadow';
    {
      // The uploaded artifact must run after tar round-trip, with the
      // same script runtime, target and SQLite engine.
      const key = bundle.targetKey(target);
      assert.deepEqual(archived.rustUpgrade, {
        format: 1,
        node: process.version,
        napi: Number(process.versions.napi),
        nodeSha256: bundle.sha256(await fs.readFile(process.execPath)),
      });
      assert.equal(archived.sourceCommit, build.sourceCommit);
      assert.equal(archived.files[native], build.files[native]);
      const probe = JSON.parse(
        execFileSync(path.join(extracted.static, native), ['--upgrade-probe'], {
          timeout: 30000,
          encoding: 'utf8',
        }),
      );
      assert.deepEqual(probe, {
        format: 1,
        sourceCommit: build.sourceCommit,
        target: key,
        sqlite: 42,
        slot: 2208988860000,
      });
      rustUpgrade = {
        ...archived.rustUpgrade,
        target: key,
        sourceCommit: build.sourceCommit,
        backendSha256: archived.files[native],
      };
    }
    await checkScriptModules(extracted.source);
    console.log('Archived script dependencies and native SQLite verified');
    const bytes = await fs.readFile(path.join(output, filename));
    const record = {
      format: 2,
      sourceCommit: build.sourceCommit,
      version: manifest.version,
      target: bundle.targetKey(target),
      filename,
      baseImage: process.env.QL_BUNDLE_BASE_IMAGE,
      ...(rustUpgrade && { rustUpgrade }),
      size: bytes.length,
      sha256: bundle.sha256(bytes),
    };
    await fs.writeFile(
      path.join(output, filename + '.json'),
      JSON.stringify(record) + '\n',
    );
    console.log(JSON.stringify(record));
    return record;
  } finally {
    await fs.rm(workspace, { recursive: true, force: true });
  }
}
module.exports = {
  minimumGlibc,
  buildBundle,
  normalizeModes,
  checkScriptModules,
};
if (require.main === module)
  buildBundle(process.argv[2] || '/ql', process.argv[3] || '/out').catch(
    (e) => {
      console.error(e);
      process.exitCode = 1;
    },
  );
