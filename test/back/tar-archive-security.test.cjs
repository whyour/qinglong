const assert = require('node:assert/strict');
const test = require('node:test');
const fs = require('node:fs/promises');
const os = require('node:os');
const path = require('node:path');
const { gzipSync } = require('node:zlib');
const tar = require('tar/core');
const {
  extractArchive,
} = require('../../cli/src/internal/maintenance/platformBundle.cjs');

function header(fields) {
  const value = new tar.Header({
    mode: 0o644,
    size: 0,
    type: 'File',
    ...fields,
  });
  value.encode();
  return Buffer.from(value.block);
}

function pax(key, value) {
  const record = `${key}=${value}\n`;
  let length = Buffer.byteLength(record) + 2;
  while (Buffer.byteLength(`${length} ${record}`) !== length)
    length = Buffer.byteLength(`${length} ${record}`);
  return Buffer.from(`${length} ${record}`);
}

test('archive validation rejects hostile PAX sizes, paths and oversized entries before writing', async (t) => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-tar-security-'));
  t.after(() => fs.rm(root, { recursive: true, force: true }));
  const destination = path.join(root, 'destination');
  await fs.mkdir(destination);
  const archive = path.join(root, 'archive.tgz');
  for (const [key, value] of [
    ['size', 'Infinity'],
    ['path', '../../outside'],
  ]) {
    const body = pax(key, value);
    await fs.writeFile(
      archive,
      gzipSync(
        Buffer.concat([
          header({
            path: 'PaxHeader',
            type: 'ExtendedHeader',
            size: body.length,
          }),
          body,
          Buffer.alloc((512 - (body.length % 512)) % 512),
          header({ path: 'qinglong/source/entry' }),
          Buffer.alloc(1024),
        ]),
      ),
    );
    await assert.rejects(extractArchive(archive, destination));
    assert.deepEqual(await fs.readdir(destination), []);
  }
  await fs.writeFile(
    archive,
    gzipSync(
      Buffer.concat([
        header({ path: 'qinglong/large', size: 2 * 1024 ** 3 + 1 }),
        Buffer.alloc(1024),
      ]),
    ),
  );
  await assert.rejects(
    extractArchive(archive, destination),
    /extraction limits/,
  );
  assert.deepEqual(await fs.readdir(destination), []);
  await assert.rejects(fs.stat(path.join(root, 'outside')), { code: 'ENOENT' });
});

test('tar 8 preserves upgrade payload names, executable modes and internal symlinks', async (t) => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-tar-payload-'));
  t.after(() => fs.rm(root, { recursive: true, force: true }));
  const source = path.join(root, 'source');
  const destination = path.join(root, 'destination');
  await fs.mkdir(path.join(source, 'qinglong'), { recursive: true });
  await fs.mkdir(destination);
  const name = '升级脚本-'.repeat(15) + '.sh';
  await fs.writeFile(
    path.join(source, 'qinglong', name),
    '#!/bin/sh\necho ok\n',
    { mode: 0o755 },
  );
  await fs.symlink(name, path.join(source, 'qinglong', 'entry'));
  const archive = path.join(root, 'archive.tgz');
  await tar.create(
    { fs, cwd: source, file: archive, gzip: true, portable: true },
    ['qinglong'],
  );
  await extractArchive(archive, destination);
  const script = path.join(destination, 'qinglong', name);
  assert.equal(await fs.readFile(script, 'utf8'), '#!/bin/sh\necho ok\n');
  assert.equal((await fs.stat(script)).mode & 0o777, 0o755);
  assert.equal(
    await fs.readlink(path.join(destination, 'qinglong', 'entry')),
    name,
  );
});
