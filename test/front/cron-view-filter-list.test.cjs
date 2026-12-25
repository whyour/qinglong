const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const ts = require('typescript');

// Exercise the actual value editor rendered by Form.List even when its fields
// update before Form.useWatch has delivered a new array snapshot.
test('cron view renders new, removed and existing filter rows safely', () => {
  const source = fs.readFileSync(
    path.join(__dirname, '../../src/pages/crontab/viewCreateModal.tsx'),
    'utf8',
  );
  const ast = ts.createSourceFile(
    'viewCreateModal.tsx',
    source,
    ts.ScriptTarget.Latest,
    true,
    ts.ScriptKind.TSX,
  );
  let operations;
  let editor;
  const visit = (node) => {
    if (
      ts.isVariableDeclaration(node) &&
      node.name.getText(ast) === 'EOperation'
    )
      operations = node.initializer.getText(ast);
    if (
      ts.isConditionalExpression(node) &&
      node.condition.getText(ast).includes('EOperation') &&
      node.whenTrue.getText(ast).includes('statusElement')
    )
      editor = node.getText(ast);
    ts.forEachChild(node, visit);
  };
  visit(ast);
  assert.ok(operations && editor);
  const js = ts.transpileModule(
    `(function render(filtersValue, name, React, Input, statusElement) {
      const EOperation = ${operations};
      return ${editor};
    })`,
    {
      compilerOptions: {
        jsx: ts.JsxEmit.React,
        target: ts.ScriptTarget.ES2020,
      },
    },
  ).outputText;
  const intl = { get: (text) => text };
  const render = new Function('intl', 'return ' + js)(intl);
  const input = (filtersValue, name) =>
    render(
      filtersValue,
      name,
      { createElement: (component) => component },
      'input',
      (property) => ['select', property],
    );
  assert.equal(input(undefined, 0), 'input');
  assert.equal(input([], 0), 'input');
  assert.equal(input([{ operation: 'In', property: 'status' }], 1), 'input');
  assert.equal(input([undefined], 0), 'input');
  assert.equal(input([{ operation: 'Reg', property: 'command' }], 0), 'input');
  assert.deepEqual(input([{ operation: 'In', property: 'status' }], 0), [
    'select',
    'status',
  ]);
  assert.deepEqual(input([{ operation: 'Nin', property: 'sub_id' }], 0), [
    'select',
    'sub_id',
  ]);
});

// The bracket follows the real control centers, not a fixed row height.
// A multi-line validation error or an expanded tags editor can shift later rows.
test('cron view relation bracket follows actual first and last control centers', () => {
  const source = fs.readFileSync(
    path.join(__dirname, '../../src/pages/crontab/viewCreateModal.tsx'),
    'utf8',
  );
  const ast = ts.createSourceFile(
    'viewCreateModal.tsx',
    source,
    ts.ScriptTarget.Latest,
    true,
    ts.ScriptKind.TSX,
  );
  let position;
  const visit = (node) => {
    if (ts.isVariableDeclaration(node) && node.name.getText(ast) === 'position')
      position = node.initializer.getText(ast);
    ts.forEachChild(node, visit);
  };
  visit(ast);
  assert.ok(position);
  const js = ts.transpileModule(`(${position})`, {
    compilerOptions: { target: ts.ScriptTarget.ES2020 },
  }).outputText;
  const run = new Function('container', 'controls', 'bracket', `return ${js}`);
  const rect = (top, height) => ({
    getBoundingClientRect: () => ({ top, height }),
  });
  const bracket = { style: {} };
  const container = { ...rect(100, 240), offsetHeight: 240 };
  run(container, [rect(130, 32), rect(186, 32), rect(272, 32)], bracket)();
  assert.deepEqual(bracket.style, {
    top: '46px',
    height: '142px',
    visibility: 'visible',
  });
  // The modal's scale animation must not shift the connector.
  run(
    { ...rect(100, 120), offsetHeight: 240 },
    [rect(115, 16), rect(186, 16)],
    bracket,
  )();
  assert.equal(bracket.style.top, '46px');
  assert.equal(bracket.style.height, '142px');
});

test('active cron view rows reserve the connector width without overflowing the modal', () => {
  const styles = fs.readFileSync(
    path.join(__dirname, '../../src/pages/crontab/index.less'),
    'utf8',
  );
  assert.match(
    styles,
    /\.view-filters-container\.active\s*{\s*\.filter-item\s*{\s*padding-inline-start: 40px;/,
  );
  assert.match(
    styles,
    /\.view-relation-button\s*{[^}]*justify-content: center;/,
  );
});
