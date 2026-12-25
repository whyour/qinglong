const assert = require('node:assert/strict');
const test = require('node:test');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const ts = require('typescript');

function handlers(page, names, tableChange = false) {
  const source = ts.createSourceFile(
    'index.tsx',
    fs.readFileSync(
      path.join(__dirname, '../../src/pages', page, 'index.tsx'),
      'utf8',
    ),
    ts.ScriptTarget.Latest,
    true,
    ts.ScriptKind.TSX,
  );
  const declarations = [];
  function visit(node) {
    if (
      ts.isVariableDeclaration(node) &&
      names.includes(node.name.getText(source))
    ) {
      declarations.push(`var ${node.getText(source)};`);
    }
    if (
      tableChange &&
      ts.isJsxSelfClosingElement(node) &&
      node.tagName.getText(source) === 'Table'
    ) {
      const change = node.attributes.properties.find(
        (attribute) =>
          ts.isJsxAttribute(attribute) &&
          attribute.name.getText(source) === 'onChange',
      );
      if (change) {
        declarations.push(
          `var onTableChange = ${change.initializer.expression.getText(
            source,
          )};`,
        );
      }
    }
    ts.forEachChild(node, visit);
  }
  visit(source);
  return ts.transpile(declarations.join('\n'), {
    target: ts.ScriptTarget.ES2020,
  });
}

function fixture(page, overrides = {}) {
  const context = {
    selected: ['old-row'],
    searchText: 'existing',
    statusFilter: [],
    pageConf: { page: 3, size: 20, sorter: {}, filters: {} },
    latestListRequest: { current: 1 },
    localStorage: { setItem() {}, getItem: () => '20' },
    intl: { get: (value) => value },
    ...overrides,
  };
  Object.assign(context, {
    setSelectedRowIds: (ids) => {
      context.selected = [...ids];
    },
    setSearchText: (value) => {
      context.searchText = value;
    },
    setPageConf: (value) => {
      context.pageConf =
        typeof value === 'function' ? value(context.pageConf) : value;
    },
    setStatusFilter: (value) => {
      context.statusFilter = value;
    },
    getDependencies: () => {},
    setLoading: () => {},
    setCronViews: () => {},
    setEnabledCronViews: () => {},
    setViewConf: () => {},
  });
  vm.createContext(context);
  vm.runInContext(
    page === 'crontab'
      ? handlers(page, ['onSearch', 'onPageChange', 'getCronViews'])
      : handlers(page, ['onSearch'], true),
    context,
  );
  return context;
}

for (const page of ['crontab', 'dependence']) {
  test(`${page}: search scope change clears selection, whitespace-only change preserves it`, () => {
    const f = fixture(page);
    f.onSearch(' existing ');
    assert.deepEqual(f.selected, ['old-row']);
    f.onSearch(' new ');
    assert.deepEqual(f.selected, []);
    assert.equal(f.searchText, 'new');
  });
}

test('cron: pagination, sorting and unchanged filters retain selection', () => {
  const f = fixture('crontab', {
    pageConf: { page: 3, size: 20, filters: { status: [1, 2] } },
  });
  f.onPageChange(
    { current: 4, pageSize: 20 },
    { status: [2, 1], sub_id: null },
    { order: 'ascend' },
  );
  assert.deepEqual(f.selected, ['old-row']);
  assert.equal(f.pageConf.page, 4);
});

test('cron: changing or clearing a filter clears hidden selection', () => {
  for (const filters of [
    { status: [2] },
    { status: null },
    { status: [1], sub_id: ['sub'] },
  ]) {
    const f = fixture('crontab', {
      pageConf: { page: 3, size: 20, filters: { status: [1] } },
    });
    f.onPageChange({ current: 1, pageSize: 20 }, filters, {});
    assert.deepEqual(f.selected, []);
  }
});

test('cron: reloading views clears selection when resetting the view', async () => {
  const f = fixture('crontab', {
    config: { apiPrefix: '/api/' },
    request: {
      get: () => Promise.resolve({ code: 200, data: [{ id: 'all' }] }),
    },
  });
  f.getCronViews();
  await new Promise(setImmediate);
  assert.deepEqual(f.selected, []);
});

test('dependency: changing or clearing status filter clears selection only on effective scope change', () => {
  const f = fixture('dependence', { statusFilter: [1, 2] });
  f.onTableChange({}, { status: [2, 1] });
  assert.deepEqual(f.selected, ['old-row']);
  f.onTableChange({}, { status: [2] });
  assert.deepEqual(f.selected, []);
  f.selected = ['another'];
  f.onTableChange({}, { status: null });
  assert.deepEqual(f.selected, []);
  f.selected = ['visible'];
  f.onTableChange({}, { status: null });
  assert.deepEqual(f.selected, ['visible']);
});
