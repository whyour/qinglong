const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const ts = require('typescript');

const source = fs.readFileSync(
  path.join(__dirname, '../../src/pages/env/index.tsx'),
  'utf8',
);
const ast = ts.createSourceFile(
  'index.tsx',
  source,
  ts.ScriptTarget.Latest,
  true,
  ts.ScriptKind.TSX,
);
const bindings = {};
let table;
function visit(node) {
  if (ts.isVariableDeclaration(node) && node.initializer) {
    bindings[node.name.getText(ast)] = node.initializer.getText(ast);
  }
  if (ts.isJsxSelfClosingElement(node) && node.tagName.getText(ast) === 'Table')
    table = node;
  ts.forEachChild(node, visit);
}
visit(ast);

const initial = [
  { id: 1, name: 'A', status: 0 },
  { id: 2, name: 'B', status: 1 },
  { id: 3, name: 'C', status: 0 },
];
const flush = () => new Promise((resolve) => setImmediate(resolve));

// Execute the actual page handlers with deterministic state updates and a
// deferred request stub. A render derives selected IDs and move eligibility.
function createPage() {
  const requests = [];
  const resolve = [];
  const request = {
    get(url) {
      requests.push({ url });
      return new Promise((done) => resolve.push(done));
    },
    put(url, payload) {
      requests.push({ url, payload });
      return new Promise((done) => resolve.push(done));
    },
  };
  const code = ts.transpileModule(
    `
    let value = initial, selectedKeys = [], searchText = '', statusFilter = [],
      sorted = false, loading = false, moving = false, rowsReady = true;
    let visibleIds, selectedRowIds, canMoveRows;
    const moveContext = { current: {} }, movePending = { current: false },
      searchRef = { current: '' }, requestSequence = { current: 0 };
    const config = { apiPrefix: '/api/' };
    const useCallback = (callback) => callback;
    const setValue = (next) => { value = next; };
    const setSelectedRowIds = (next) => { selectedKeys = next; };
    const setSearchText = (next) => { searchText = next; };
    const setStatusFilter = (next) => { statusFilter = next; };
    const setSorted = (next) => { sorted = next; };
    const setLoading = (next) => { loading = next; };
    const setMoving = (next) => { moving = next; };
    const setRowsReady = (next) => { rowsReady = next; };
    function render() {
      visibleIds = ${bindings.visibleIds};
      selectedRowIds = ${bindings.selectedRowIds};
      canMoveRows = ${bindings.canMoveRows};
      moveContext.current = { value, canMoveRows };
      return { value, selectedRowIds, loading, canMoveRows };
    }
    ${['getEnvs', 'onSearch', 'onSelectChange', 'onTableChange', 'moveRow']
      .map((name) => 'const ' + name + ' = ' + bindings[name] + ';')
      .join('\n')}
    render();
    return { render, getEnvs, onSearch, onSelectChange, onTableChange, moveRow, setValue };
  `,
    { compilerOptions: { target: ts.ScriptTarget.ES2022 } },
  ).outputText;
  const page = new Function('request', 'initial', code)(request, initial);
  return { ...page, requests, resolve };
}

test('selection is limited to the visible dataset and cleared on new search/filter', async () => {
  const p = createPage();
  p.onSelectChange([1, 3, 999]);
  assert.deepEqual(p.render().selectedRowIds, [1, 3]);
  p.onTableChange({}, {}, { order: 'descend' }, { action: 'sort' });
  assert.deepEqual(p.render().selectedRowIds, [1, 3]); // sorting preserves selection
  p.onTableChange({}, { status: [1] }, {}, { action: 'filter' });
  assert.deepEqual(p.render().selectedRowIds, []);
  p.onSelectChange([1, 2]);
  assert.deepEqual(p.render().selectedRowIds, [2]);
  p.setValue([initial[0], initial[2]]);
  assert.deepEqual(p.render().selectedRowIds, []);
  p.onTableChange({}, { status: null }, {}, { action: 'filter' });
  p.render();
  p.onSelectChange([1]);
  p.onSearch(' A & # ');
  assert.deepEqual(p.render().selectedRowIds, []);
  assert.equal(p.render().canMoveRows, false);
  const first = p.getEnvs();
  assert.equal(p.requests[0].url, '/api/envs?searchValue=A%20%26%20%23');
  p.resolve[0]({ code: 200, data: [initial[0]] });
  await first;
  assert.deepEqual(p.render().value, [initial[0]]);
});

test('latest search wins even when earlier requests resolve later', async () => {
  const p = createPage();
  p.onSearch('A');
  const first = p.getEnvs();
  p.onSearch('B');
  const latest = p.getEnvs();
  p.resolve[0]({ code: 200, data: [initial[0]] });
  await first;
  assert.equal(p.render().loading, true);
  assert.deepEqual(p.render().value, []);
  p.resolve[1]({ code: 200, data: [initial[1]] });
  await latest;
  assert.equal(p.render().loading, false);
  assert.deepEqual(p.render().value, [initial[1]]);
  p.onSearch('C');
  const third = p.getEnvs();
  p.onSearch('');
  const fourth = p.getEnvs();
  p.resolve[3]({ code: 200, data: initial });
  await fourth;
  p.resolve[2]({ code: 200, data: [initial[2]] });
  await third;
  assert.deepEqual(p.render().value, initial);
  assert.equal(p.render().canMoveRows, true);
});

test('drag only submits matching IDs and indexes in unmodified natural order', async () => {
  const p = createPage();
  p.moveRow(0, 1, 3, 2);
  p.moveRow(0, 1, 1, 3);
  p.moveRow(0, 0, 1, 1);
  p.moveRow(0, 999, 1, 2);
  assert.equal(p.requests.length, 0);
  p.onTableChange({}, {}, [{ order: 'ascend' }], { action: 'sort' });
  p.moveRow(0, 1, 1, 2);
  assert.equal(p.render().canMoveRows, false);
  p.onTableChange({}, { status: [0] }, {}, { action: 'filter' });
  p.moveRow(0, 1, 1, 3);
  assert.equal(p.render().canMoveRows, false);
  assert.equal(p.requests.length, 0);
  p.onTableChange({}, { status: null }, {}, { action: 'filter' });
  assert.equal(p.render().canMoveRows, true);
  p.onSelectChange([1, 3]);
  p.moveRow(0, 1, 1, 2);
  p.moveRow(0, 1, 1, 2);
  assert.deepEqual(p.requests, [
    { url: '/api/envs/1/move', payload: { fromIndex: 0, toIndex: 1 } },
  ]);
  p.resolve[0]({ code: 200 });
  await flush();
  assert.equal(p.render().canMoveRows, false);
  assert.equal(p.requests[1].url, '/api/envs?searchValue=');
  p.resolve[1]({ code: 200, data: [initial[1], initial[0], initial[2]] });
  await flush();
  assert.equal(p.render().canMoveRows, true);
  assert.deepEqual(
    p.render().value.map(({ id }) => id),
    [2, 1, 3],
  );
  assert.deepEqual(p.render().selectedRowIds, [1, 3]);
  const reload = p.getEnvs();
  p.resolve[2]({ code: 500 });
  await reload;
  assert.equal(p.render().canMoveRows, false);
});

test('virtual row sends stable record IDs and table owns filter/sort events', () => {
  const attr = (name) =>
    table.attributes.properties
      .find((p) => p.name?.getText(ast) === name)
      ?.initializer?.expression?.getText(ast);
  assert.equal(attr('onChange'), 'onTableChange');
  assert.match(attr('onRow'), /envId: record.id/);
  assert.match(attr('onRow'), /canMove: canMoveRows/);
  assert.match(bindings.DragableBodyRow, /canDrag: \(\) => canMove/);
  assert.match(bindings.DragableBodyRow, /canDrop: \(\) => canMove/);
  assert.match(
    bindings.DragableBodyRow,
    /moveRow\(item.index, index, item.envId, envId\)/,
  );
});

test('the same search can be retried after a failed load', async () => {
  const p = createPage();
  p.onSearch('A');
  const first = p.getEnvs();
  p.resolve[0]({ code: 500 });
  await first;
  assert.equal(p.render().loading, false);
  p.onSearch('A');
  assert.equal(p.requests[1].url, '/api/envs?searchValue=A');
  p.resolve[1]({ code: 200, data: [initial[0]] });
  await flush();
  assert.deepEqual(p.render().value, [initial[0]]);
  assert.equal(p.render().loading, false);
});
