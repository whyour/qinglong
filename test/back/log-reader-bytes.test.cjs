const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const os = require('node:os');
const path = require('node:path');
const load = require('../helpers/load-security-module.cjs');
const { readLogChunk } = require('../../back/shared/logReader');

test('byte log reads preserve text, UTF-8 boundaries and follow/reset metadata', async (t) => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-log-bytes-'));
  t.after(() => fs.rm(root, { recursive: true, force: true }));
  const file = path.join(root, 'run.log');
  await fs.writeFile(file, '中文🚀\n'.repeat(10000));
  const compare = async (options = {}) => {
    const text = await readLogChunk(file, options);
    const bytes = await readLogChunk(file, options, true);
    assert.ok(Buffer.isBuffer(bytes.content));
    assert.deepEqual(
      { ...bytes, content: bytes.content.toString('utf8') },
      text,
    );
    return bytes;
  };
  await compare();
  await compare({ offset: 2, limit: 8192 });
  const first = await compare({ offset: 0, limit: 1024 * 1024, follow: true });
  const resume = {
    offset: first.nextOffset,
    cursor: first.cursor,
    follow: true,
  };
  await compare(resume);
  await fs.appendFile(file, '新增🚀\n');
  await compare(resume);
  await fs.writeFile(file, '重写🚀\n');
  assert.equal((await compare(resume)).reset, true);
  await fs.unlink(file);
  const missing = await compare();
  assert.equal(missing.content.length, 0);
});

test('the HTTP byte reader allocates no decoded large strings and preserves close errors', async (t) => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-log-byte-close-'));
  t.after(() => fs.rm(root, { recursive: true, force: true }));
  const content = '中文🚀'.repeat(100000);
  const file = path.join(root, 'large.log');
  await fs.writeFile(file, content);
  let decodes = 0,
    closes = 0,
    closeError;
  const original = Buffer.prototype.toString;
  t.mock.method(Buffer.prototype, 'toString', function (...args) {
    if (this.length === Buffer.byteLength(content) && args[0] === 'utf8')
      decodes++;
    return original.apply(this, args);
  });
  const reader = load('back/shared/logReader.ts', {
    'fs/promises': {
      ...fs,
      async open(...args) {
        const handle = await fs.open(...args);
        const close = handle.close.bind(handle);
        handle.close = async () => {
          closes++;
          await close();
          if (closeError) throw closeError;
        };
        return handle;
      },
    },
  });
  const rows = await Promise.all(
    Array.from({ length: 8 }, () =>
      reader.readLogChunk(file, { offset: 0, limit: 1024 * 1024 }, true),
    ),
  );
  assert.equal(closes, 8);
  assert.equal(decodes, 0);
  const expected = Buffer.from(content);
  assert.ok(rows.every((row) => row.content.equals(expected)));
  closeError = Object.assign(new Error('close failed'), { code: 'ENOENT' });
  await assert.rejects(
    reader.readLogChunk(file, {}, true),
    (error) => error === closeError,
  );
  assert.equal(closes, 9);
});
