// Export the runtime subset used by legacy tasks, without shipping the
// panel dependency graph, npm install tools or the SQLite build tree.
const fs = require('node:fs');
const path = require('node:path');
const { execFileSync } = require('node:child_process');
const root = path.resolve('node_modules');
const out = path.resolve(process.argv[2]);
const sqlite = fs.realpathSync(path.join(root, 'sqlite3'));
const { TARGETARCH, TARGETVARIANT, LIBC } = process.env;
const arch =
  { amd64: 'x64', 386: 'ia32', ppc64le: 'ppc64' }[TARGETARCH] || TARGETARCH;
if (
  !['x64', 'arm64', 'ppc64', 's390x', 'arm', 'ia32'].includes(arch) ||
  !['glibc', 'musl'].includes(LIBC)
)
  throw new Error('Unsupported script runtime target');
if (
  arch === 'arm' &&
  (LIBC !== 'musl' || !['v6', 'v7'].includes(TARGETVARIANT))
)
  throw new Error('Expected an ARM musl variant');
const libc = arch === 'arm' ? 'musl-arm' + TARGETVARIANT : LIBC;
const binding = path.join(
  sqlite,
  'lib',
  'binding',
  'napi-v6-linux-' + arch,
  'node_sqlite3.node',
);
// Install only the lockfile-selected binding for the target, on the native
// builder. Never fall back to compiling a build-host binary for a guest.
if (!fs.existsSync(binding)) {
  execFileSync(
    process.execPath,
    [
      'vendor/node-pre-gyp/bin/node-pre-gyp',
      'install',
      '--target_platform=linux',
      '--target_arch=' + arch,
      '--target_libc=' + libc,
      '--fallback-to-build=false',
    ],
    { cwd: sqlite, stdio: 'inherit' },
  );
}
const sqliteOut = path.join(out, 'sqlite3');
fs.mkdirSync(path.join(sqliteOut, 'lib'), { recursive: true });
for (const file of [
  'LICENSE',
  'package.json',
  'lib/sqlite3.js',
  'lib/trace.js',
]) {
  fs.copyFileSync(path.join(sqlite, file), path.join(sqliteOut, file));
}
fs.copyFileSync(binding, path.join(sqliteOut, 'lib/node_sqlite3.node'));
fs.writeFileSync(
  path.join(sqliteOut, 'lib/sqlite3-binding.js'),
  "module.exports = require('./node_sqlite3.node');\n",
);
for (const name of [
  'cron-parser',
  'dayjs',
  'dotenv',
  'js-yaml',
  'lodash',
  'uuid',
]) {
  const source = fs.realpathSync(path.join(root, name));
  const dest = path.join(out, name);
  fs.cpSync(source, dest, {
    recursive: true,
    dereference: true,
    filter: (file) => path.basename(file) !== 'node_modules',
  });
  // The pinned versions of cron-parser and js-yaml have one pure JS
  // dependency each. Resolve from the original package's pnpm directory.
  const dependency = { 'cron-parser': 'luxon', 'js-yaml': 'argparse' }[name];
  if (dependency) {
    const folder = path.join(path.dirname(source), dependency);
    fs.cpSync(fs.realpathSync(folder), path.join(out, dependency), {
      recursive: true,
      dereference: true,
      filter: (file) => path.basename(file) !== 'node_modules',
    });
  }
}
