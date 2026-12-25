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
