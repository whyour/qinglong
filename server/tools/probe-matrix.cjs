// Run using the actual target Node with the staged production dependencies.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { createHash } = require('node:crypto');
const { createRequire } = require('node:module');
const { endianness } = require('node:os');

const target = process.env.QL_MATRIX_KEY;
const [, arch, libc] = target.split('-');
const arm = arch === 'armv6' || arch === 'armv7';
assert.equal(process.platform, 'linux');
assert.equal(process.arch, arm ? 'arm' : arch);
assert.equal(endianness(), arch === 's390x' ? 'BE' : 'LE');
if (arm) {
  assert.equal(process.config.variables.arm_float_abi, 'hard');
  assert.equal(
    Math.min(7, Number(process.config.variables.arm_version)),
    Number(arch.slice(-1)),
  );
}
const glibc = process.report.getReport().header.glibcVersionRuntime;
assert.equal(glibc ? 'glibc' : 'musl', libc);
const root = fs.realpathSync(process.cwd());
const load = createRequire(path.join(root, 'package.json'));
const hash = (file) =>
  createHash('sha256').update(fs.readFileSync(file)).digest('hex');
for (const name of [
  'sqlite3',
  'sequelize',
  'cron-parser',
  '@grpc/grpc-js',
  'undici',
]) {
  assert(fs.realpathSync(load.resolve(name)).startsWith(root + path.sep));
  load(name);
}
const addon = Object.keys(require.cache).filter((file) =>
  file.endsWith('/node_sqlite3.node'),
);
assert.equal(addon.length, 1);
assert(fs.realpathSync(addon[0]).startsWith(root + path.sep));
const sqlite = load('sqlite3');
const db = new sqlite.Database(':memory:');
db.serialize(() => {
  db.run('CREATE TABLE test(v INTEGER)');
  db.run('INSERT INTO test VALUES(42)');
  db.get('SELECT v FROM test', (err, row) => {
    assert.ifError(err);
    assert.equal(row.v, 42);
    db.close((error) => {
      assert.ifError(error);
      console.log(
        JSON.stringify({
          target,
          bindingSha256: hash(addon[0]),
          lockfileSha256: hash('pnpm-lock.yaml'),
          sqlite: row.v,
          profile: {
            format: 1,
            node: process.version,
            napi: Number(process.versions.napi),
            nodeSha256: hash(process.env.QL_NODE_FILE || process.execPath),
          },
        }),
      );
    });
  });
});
