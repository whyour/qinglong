const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const path = require('node:path');
const os = require('node:os');
const { minimumGlibc } = require('../../scripts/build-upgrade-bundle.cjs');

test('glibc floor follows the native payloads and Debian 12 baseline', async (t) => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-glibc-'));
  t.after(() => fs.rm(root, { recursive: true, force: true }));
  const files = [
    'build/qinglong-runtime-shadow',
    'node_modules/sqlite3/lib/node_sqlite3.node',
  ].map((f) => path.join(root, f));
  for (const file of files) {
    await fs.mkdir(path.dirname(file), { recursive: true });
    await fs.writeFile(file, '\x7fELF\0GLIBC_2.2.5\0GLIBC_2.34\0');
  }
  assert.equal(await minimumGlibc(root, root), '2.36');
  await fs.appendFile(files[1], 'GLIBC_2.38\0');
  assert.equal(await minimumGlibc(root, root), '2.38');
  await fs.appendFile(files[0], 'GLIBC_2.41\0');
  assert.equal(await minimumGlibc(root, root), '2.41');
  await fs.writeFile(files[1], '\x7fELF');
  await assert.rejects(minimumGlibc(root, root), /Missing glibc/);
});
