// Embedded in the running, installed binary. Only the installed CLI verifies
// the package. It never gets the stop/start hooks for a native installation.
const fs = require('node:fs/promises');
const path = require('node:path');
const { randomUUID } = require('node:crypto');
const { QL_DIR: root, QL_DATA_DIR: data, QL_RUST_BASE: base } = process.env;
const tmp = path.join(root, '.tmp');
const installed = path.join(root, 'cli/src/internal/maintenance');
const artifacts = require(path.join(installed, 'upgradeArtifacts.cjs'));
const jobs = require(path.join(installed, 'panelUpgrade.cjs'));
const native = 'build/qinglong-runtime-shadow';
const branch = artifacts.releaseBranch(process.env);
const [mode, id] = process.argv.slice(1);
const active = ['starting', 'running', 'restarting'];
const state = path.join(tmp, 'panel-upgrade.json');
async function publish(value) {
  const temp = state + '.' + randomUUID();
  await fs.writeFile(temp, JSON.stringify(value), { flag: 'wx', mode: 0o600 });
  await fs.rename(temp, state);
}
async function describe(selected) {
  const manifest = JSON.parse(
    await fs.readFile(path.join(selected.static, 'build-info.json'), 'utf8'),
  );
  const version = (
    await fs.readFile(path.join(selected.source, 'version.yaml'), 'utf8')
  ).match(
    /^\uFEFF?version:\s*["']?(\d+\.\d+\.\d+(?:-[\w.-]+)?(?:\+[\w.-]+)?)/m,
  )?.[1];
  const digest = manifest.files[native];
  if (
    !version ||
    !/^[0-9a-f]{64}$/.test(digest) ||
    (process.env.QL_RUST_RELEASE_SHA256 &&
      process.env.QL_RUST_RELEASE_SHA256 !== digest)
  )
    throw Error('Rust release missing or not trusted');
  return {
    version,
    sourceCommit: manifest.sourceCommit,
    backendSha256: digest,
    stageDirectory: path.basename(path.dirname(selected.source)),
  };
}
async function requireDir(dir) {
  if (!(await fs.lstat(dir)).isDirectory())
    throw Error('Invalid release directory');
}
async function prepare(job) {
  const selected = await artifacts.selectedUpgrade(tmp, branch, process.env);
  const meta = await describe(selected);
  if (Object.keys(meta).some((k) => meta[k] !== job[k]))
    throw Error('Prepared package changed');
  const slots = path.join(base, '.rust-releases');
  await fs.mkdir(slots, { recursive: true, mode: 0o700 });
  await requireDir(slots);
  const dest = path.join(slots, job.id);
  await fs.mkdir(dest, { mode: 0o700 });
  try {
    // Keep the running tree and its task dependencies live through the drain.
    for (const entry of await fs.readdir(selected.source)) {
      if (
        ['data', '.tmp', '.git', '.env', 'static', '.rust-releases'].includes(
          entry,
        )
      )
        continue;
      await fs.cp(path.join(selected.source, entry), path.join(dest, entry), {
        recursive: true,
        verbatimSymlinks: true,
        force: false,
        errorOnExist: true,
      });
    }
    const assets = path.join(dest, 'static');
    await fs.cp(selected.static, assets, {
      recursive: true,
      verbatimSymlinks: true,
    });
    await artifacts.verifyUpgrade(dest, assets);
    const copied = await describe({ static: assets, source: dest });
    for (const k of ['version', 'backendSha256', 'sourceCommit'])
      if (copied[k] !== meta[k]) throw Error('Copied release changed');
    for (const name of [
      'shell/cron-command.py',
      'back/shared/managedExit.cjs',
      'cli/src/internal/maintenance/panelUpgrade.cjs',
      'cli/src/internal/maintenance/upgradeArtifacts.cjs',
    ]) {
      if (!(await fs.lstat(path.join(dest, name))).isFile())
        throw Error('Missing release component');
    }
    const modules = path.join(dest, 'node_modules');
    const ready = JSON.parse(
      await fs.readFile(
        path.join(path.dirname(selected.source), 'ready.json'),
        'utf8',
      ),
    );
    if (ready.dependenciesChanged) await requireDir(modules);
    else
      await fs.symlink(
        await fs.realpath(path.join(root, 'node_modules')),
        modules,
      );
    await fs.symlink(data, path.join(dest, 'data'));
    await fs.mkdir(path.join(dest, '.tmp'), { mode: 0o700 });
    await fs
      .copyFile(path.join(root, '.env'), path.join(dest, '.env'))
      .catch((e) => {
        if (e.code !== 'ENOENT') throw e;
      });
    await fs.chmod(path.join(assets, native), 0o755);
    return job;
  } catch (error) {
    await fs.rm(dest, { recursive: true, force: true });
    throw error;
  }
}
async function run() {
  const current = await jobs.getStatus(tmp);
  if (mode === 'prepare') {
    if (
      !current.rust ||
      current.id !== id ||
      current.pid !== process.ppid ||
      current.status !== 'running'
    )
      throw Error('Native job lost ownership');
    return prepare(current);
  }
  if (mode !== 'admit') throw Error('Unknown action');
  if (active.includes(current.status)) {
    if (current.action !== 'apply') throw Error('Conflicting upgrade');
    return { job: current, created: false };
  }
  if (root === data || ![base, data, root].every((p) => path.isAbsolute(p)))
    throw Error('Separate installation and data roots required');
  const selected = await artifacts.selectedUpgrade(tmp, branch, process.env, {
    metadataOnly: true,
  });
  const metadata = await describe(selected);
  if (current.status === 'ready') {
    const manifest = JSON.parse(
      await fs.readFile(path.join(selected.static, 'build-info.json'), 'utf8'),
    );
    if (
      current.sourceCommit !== metadata.sourceCommit ||
      current.version !== metadata.version ||
      current.stageDirectory !== metadata.stageDirectory ||
      current.backendSha256 !== manifest.files['build/app.js']
    )
      throw Error('Prepared package changed');
  }
  const job = {
    id: randomUUID(),
    action: 'apply',
    status: 'running',
    phase: 'verifying',
    pid: process.ppid,
    startedAt: Date.now(),
    rust: true,
    ...metadata,
  };
  await fs.writeFile(
    path.join(tmp, 'panel-upgrade.log'),
    'Verifying native panel release\n',
    { mode: 0o600 },
  );
  await publish(job);
  return { job, created: true };
}
artifacts
  .withUpgradeLock(path.join(tmp, 'panel-job-launch'), () =>
    artifacts.withUpgradeLock(tmp, run),
  )
  .then((v) => process.stdout.write(JSON.stringify(v)))
  .catch((e) => {
    console.error(e.message);
    process.exitCode = 1;
  });
