// Only installed code is loaded here. Transport, extraction, manifest and
// platform decisions live in the Rust worker. Node supplies its own ABI and
// probes the Node dependencies still shipped for scripts and rollback.
const path = require('node:path');
const installed = path.join(process.env.QL_DIR, 'cli/src/internal/maintenance');
const { runtimeTarget, smokeDependencies } = require(path.join(
  installed,
  'platformBundle.cjs',
));
const {
  prestartBackend,
  repairDependencies,
  dependencyFailure,
} = require(path.join(installed, 'upgradePrestart.cjs'));
const [action, source, assets] = process.argv.slice(1);

async function probe() {
  const target = await runtimeTarget();
  if (action === 'runtime') {
    process.stdout.write(
      JSON.stringify({
        target,
        node: process.version,
        napi: Number(process.versions.napi),
        execPath: process.execPath,
      }),
    );
    return;
  }
  const signal = AbortSignal.timeout(600000);
  if (action === 'repair') {
    await repairDependencies(source, { target, signal, env: process.env });
    return;
  }
  try {
    if (action === 'dependencies') await smokeDependencies(source, signal);
    else if (action === 'prestarting')
      await prestartBackend({ source, static: assets }, { target, signal });
    else throw Error('Unknown upgrade probe');
  } catch (error) {
    console.error(error.message);
    process.exitCode = dependencyFailure(error) ? 42 : 1;
  }
}
probe().catch((error) => {
  console.error(error.message);
  process.exitCode = 1;
});
