// Run the differential suite before publishing any observations. The optional
// strict run fails while even one registered route lacks a native success case.
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');

const [output, mode] = process.argv.slice(2);
if (
  !output ||
  (mode && mode !== '--require-native') ||
  !process.env.QL_PANEL_BASELINE_ROOT
) {
  throw new Error(
    'Set QL_PANEL_BASELINE_ROOT and run migration-gate.cjs REPORT.json [--require-native]',
  );
}
const root = path.resolve(__dirname, '../../..');
if (
  fs.realpathSync(root) === fs.realpathSync(process.env.QL_PANEL_BASELINE_ROOT)
)
  throw new Error('Use a separate Node baseline checkout');
const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'ql-routes-'));
try {
  const observations = path.join(temp, 'observations.json');
  const run = spawnSync(
    process.execPath,
    [
      '-r',
      'ts-node/register/transpile-only',
      '--test',
      '--test-concurrency=1',
      'server/tests/contracts/contract.test.cjs',
      'server/tests/contracts/panel-contract.test.cjs',
    ],
    {
      cwd: root,
      stdio: 'inherit',
      env: {
        ...process.env,
        TS_NODE_PROJECT: path.join(root, 'back/tsconfig.json'),
        QL_PANEL_BASELINE_ROOT: fs.realpathSync(
          process.env.QL_PANEL_BASELINE_ROOT,
        ),
        QL_PANEL_ROUTE_OBSERVATIONS: observations,
      },
    },
  );
  if (run.error) throw run.error;
  if (run.status !== 0) throw new Error('Differential suite did not pass');
  const routes = JSON.parse(fs.readFileSync(observations, 'utf8'));
  if (
    !routes.length ||
    new Set(routes.map((r) => r.method + ' ' + r.path)).size !== routes.length
  )
    throw new Error('Invalid baseline inventory');
  const nativeSuccess = routes.filter(
    (r) =>
      r.nativeBusinessSuccess === true &&
      r.nativeStatuses.includes(200) &&
      (!r.hybridDenialMatched || r.nativeDenialMatched === true),
  ).length;
  const summary = {
    registered: routes.length,
    nativeSuccess,
    pendingNativeSuccess: routes.length - nativeSuccess,
    nativeDenials: routes.filter((r) => r.nativeDenialMatched).length,
    hybridDenials: routes.filter((r) => r.hybridDenialMatched).length,
  };
  fs.writeFileSync(output, JSON.stringify({ summary, routes }, null, 2) + '\n');
  console.log(JSON.stringify(summary));
  if (mode && summary.pendingNativeSuccess) process.exitCode = 2;
} finally {
  fs.rmSync(temp, { recursive: true, force: true });
}
