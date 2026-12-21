const fs = require('node:fs/promises');
const { Worker } = require('node:worker_threads');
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

// Emulated ARMv7 can spend the whole probe deadline starting a second
// Node process. Use a fresh module cache for each build tree. The installer
// still verifies downloaded payloads in a separate process.
async function checkBuildDependencies(source, target) {
  if (bundle.targetKey(target) !== 'linux-armv7-musl') {
    return bundle.smokeDependencies(source);
  }
  await new Promise((resolve, reject) => {
    const worker = new Worker(bundle.dependencyProbe, {
      eval: true,
      workerData: { source },
      execArgv: [],
      env: { ...process.env, NODE_PATH: '', NODE_OPTIONS: '' },
    });
    let verified = false;
    const timer = setTimeout(() => {
      reject(new Error('ARMv7 dependency probe timed out'));
      void worker.terminate();
    }, 30000);
    worker.once('message', (value) => {
      verified = value === 42;
    });
    worker.once('error', reject);
    worker.once('exit', (code) => {
      clearTimeout(timer);
      if (code === 0 && verified) resolve();
      else reject(new Error('ARMv7 dependency probe did not verify SQLite'));
    });
  });
}

async function buildBundle(root, output) {
  root = path.resolve(root);
  output = path.resolve(output);
  const target = await bundle.runtimeTarget();
  if (process.platform !== 'linux')
    throw new Error('Release bundles must be built and probed on Linux');
  const build = await verifyUpgrade(root, path.join(root, 'static'));
  await checkBuildDependencies(root, target);
  await fs.mkdir(output, { recursive: true });
  const workspace = await fs.mkdtemp(path.join(output, '.bundle-'));
  try {
    const payload = path.join(workspace, 'qinglong');
    const source = path.join(payload, 'source'),
      staticRoot = path.join(payload, 'static');
    await fs.mkdir(source, { recursive: true });
    const excluded = new Set([
      '.git',
      '.tmp',
      '.env',
      'data',
      'static',
      'output',
      'node_modules',
    ]);
    for (const name of await fs.readdir(root)) {
      if (excluded.has(name)) continue;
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
      sourceCommit: build.sourceCommit,
      version: JSON.parse(
        await fs.readFile(path.join(root, 'package.json'), 'utf8'),
      ).version,
      lockfileSha256: build.lockfileSha256,
      target: {
        platform: target.platform,
        arch: target.arch,
        libc: target.libc,
        libcMinimum: target.libcVersion,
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
    if (build.rustUpgrade || build.files[native]) {
      // The uploaded artifact must run after tar round-trip, with the
      // identical Node executable that verified the SQLite bindings.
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
    await checkBuildDependencies(extracted.source, target);
    console.log('Archived production dependencies and SQLite verified');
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
module.exports = { buildBundle, normalizeModes, checkBuildDependencies };
if (require.main === module)
  buildBundle(process.argv[2] || '/ql', process.argv[3] || '/out').catch(
    (e) => {
      console.error(e);
      process.exitCode = 1;
    },
  );
