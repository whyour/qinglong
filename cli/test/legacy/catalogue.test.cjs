const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const path = require('node:path');
const { openOperations } = require('../../dist/remote/api/openOperations');

test('OpenAPI catalogue covers every active registered backend route; retired 410 routes are explicit', async () => {
  const root = path.resolve(__dirname, '../../../back/api');
  const expected = [];
  const retired = new Set([
    'GET configs/:file',
    'GET scripts/:file',
    'GET logs/:file',
  ]);
  const index = await fs.readFile(path.join(root, 'index.ts'), 'utf8');
  for (const filename of await fs.readdir(root)) {
    if (!filename.endsWith('.ts') || filename === 'index.ts') continue;
    const source = await fs.readFile(path.join(root, filename), 'utf8');
    assert.ok(
      index.includes(`'./${filename.slice(0, -3)}'`),
      `Unregistered API module ${filename}`,
    );
    const mount = /app\.use\(['"]([^'"]+)['"]/.exec(source);
    assert.ok(mount, filename);
    for (const m of source.matchAll(
      /route\.(get|post|put|delete|patch)\(\s*['"]([^'"]+)['"]/g,
    )) {
      const endpoint = [mount[1], m[2]]
        .join('/')
        .split('/')
        .filter(Boolean)
        .join('/');
      const key = `${m[1].toUpperCase()} ${endpoint}`;
      if (!retired.has(key)) expected.push(key);
      else assert.match(source.slice(m.index, m.index + 200), /code: 410/);
    }
  }
  const actual = openOperations.map((op) => `${op.method} ${op.path}`);
  assert.equal(new Set(actual).size, actual.length);
  assert.equal(
    new Set(openOperations.map((op) => op.name)).size,
    openOperations.length,
  );
  assert.deepEqual(actual.sort(), expected.sort());
});
