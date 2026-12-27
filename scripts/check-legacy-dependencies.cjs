const { Worker } = require('node:worker_threads');
const path = require('node:path');
const bundle = require('../cli/src/internal/maintenance/platformBundle.cjs');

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

module.exports = { checkBuildDependencies };
