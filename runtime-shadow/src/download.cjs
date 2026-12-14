// The standalone panel supervises this process directly. Only the legacy PM2
// path needs to orphan a worker before stopping its own parent.
const fs = require('node:fs');
const path = require('node:path');
const { randomUUID } = require('node:crypto');
const root = process.env.QL_DIR;
const tmp = path.join(root, '.tmp');
const installed = path.join(root, 'cli/src/internal/maintenance');
const jobs = require(path.join(installed, 'panelUpgrade.cjs'));
const artifacts = require(path.join(installed, 'upgradeArtifacts.cjs'));

async function admitDownload() {
  const current = await jobs.getStatus(tmp);
  if (['starting', 'running', 'restarting'].includes(current.status)) {
    if (current.action !== 'download') throw Error('Conflicting upgrade');
    return { state: current };
  }
  if (current.status === 'ready') return { state: current };
  const state = {
    id: randomUUID(),
    action: 'download',
    status: 'starting',
    phase: 'downloading',
    startedAt: Date.now(),
  };
  // Rust opens the log with O_APPEND | O_NOFOLLOW. A duplicate request
  // must not truncate an existing job's log.
  fs.ftruncateSync(2, 0);
  await jobs.saveState(tmp, state);
  return { state, created: true };
}

async function runDownload() {
  const { state, created } = await artifacts.withUpgradeLock(
    path.join(tmp, 'panel-job-launch'),
    admitDownload,
  );
  process.stdout.write(JSON.stringify(state) + '\n');
  if (created) await jobs.runJob({ root, tmp }, state.id);
}

runDownload().catch(() => {
  process.exitCode = 1;
});
