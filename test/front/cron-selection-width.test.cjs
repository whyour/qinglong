const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const ts = require('typescript');

test('the cron table preserves server-page selection and supplies a numeric virtual column width', () => {
  const source = fs.readFileSync(
    path.join(__dirname, '../../src/pages/crontab/index.tsx'),
    'utf8',
  );
  const ast = ts.createSourceFile(
    'index.tsx',
    source,
    ts.ScriptTarget.Latest,
    true,
    ts.ScriptKind.TSX,
  );
  let selection;
  let table;
  function visit(node) {
    if (
      ts.isVariableDeclaration(node) &&
      node.name.getText(ast) === 'rowSelection'
    )
      selection = node.initializer;
    if (
      ts.isJsxSelfClosingElement(node) &&
      node.tagName.getText(ast) === 'Table'
    )
      table = node;
    ts.forEachChild(node, visit);
  }
  visit(ast);
  assert.ok(selection && table);
  const attrs = table.attributes.properties;
  const getAttr = (name) =>
    attrs.find((attr) => attr.name?.getText(ast) === name)?.initializer
      ?.expression;
  assert.equal(getAttr('rowSelection').getText(ast), 'rowSelection');
  const virtual = Function(
    'isPhone',
    'pageConf',
    'return ' + getAttr('virtual').getText(ast),
  );
  assert.equal(virtual(false, { size: 20 }), false);
  assert.equal(virtual(false, { size: 50 }), true);
  assert.equal(virtual(true, { size: 50 }), false);

  const selectedRowIds = [1, 2];
  const onSelectChange = () => {};
  const rowSelection = Function(
    'selectedRowIds',
    'onSelectChange',
    'return (' + selection.getText(ast) + ')',
  )(selectedRowIds, onSelectChange);

  // The virtual width allocator treats an unspecified column as flexible.
  assert.equal(rowSelection.columnWidth, 32);
  assert.equal(rowSelection.preserveSelectedRowKeys, true);
  assert.equal(rowSelection.selectedRowKeys, selectedRowIds);
  assert.equal(rowSelection.onChange, onSelectChange);

  const height = attrs.find(
    (attr) =>
      ts.isJsxSpreadAttribute(attr) &&
      attr.expression.getText(ast).includes('listItemHeight'),
  );
  assert.ok(height);
  const virtualProps = Function(
    'isPhone',
    'pageConf',
    'return ' + height.expression.getText(ast),
  );
  assert.deepEqual(virtualProps(false, { size: 20 }), {});
  assert.deepEqual(virtualProps(true, { size: 500 }), {});
  assert.deepEqual(virtualProps(false, { size: 500 }), { listItemHeight: 69 });
  const css = fs.readFileSync(
    path.join(__dirname, '../../src/pages/crontab/index.less'),
    'utf8',
  );
  assert.match(
    css,
    /\.ant-table-tbody-virtual\s+\.ant-table-row\s*\{\s*min-height:\s*69px/,
  );
});
