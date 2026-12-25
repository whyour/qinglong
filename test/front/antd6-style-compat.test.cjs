const assert = require('node:assert/strict');
const test = require('node:test');
const fs = require('node:fs');
const path = require('node:path');
const ts = require('typescript');

const read = (file) =>
  fs.readFileSync(path.resolve(__dirname, '../../src', file), 'utf8');

test('long tooltips target both regular and unique AntD 6 containers', () => {
  const css = read('layouts/index.less');
  assert.doesNotMatch(css, /\.ant-tooltip-inner\b/);
  assert.match(
    css,
    /\.ant-tooltip\s+\.ant-tooltip-container,\s*\.ant-tooltip-unique-container\s*\{[^}]*max-height:\s*300px[^}]*overflow-y:\s*auto/s,
  );
});

test('pinned cron rows style both regular and virtual cells without overriding selection or hover', () => {
  const css = read('pages/crontab/index.less');
  assert.match(
    css,
    /\.cron\.pinned-cron:not\(\.ant-table-row-selected\)\s*>\s*\.ant-table-cell:not\(\.ant-table-cell-row-hover\)\s*\{[^}]*background:/s,
  );
  assert.match(
    css,
    /\.ant-table-tbody-virtual\s+\.ant-table-row\s*\{\s*min-height:\s*69px/,
  );
});

test('queue and version history borders use the current theme split token', () => {
  for (const file of [
    'pages/dashboard/index.less',
    'pages/script/historyDrawer.module.less',
  ]) {
    const css = read(file);
    assert.doesNotMatch(css, /--ant-border-color-split/);
    assert.match(css, /var\(--ant-color-split\)/);
  }
});

test('tag lists supply their own spacing instead of relying on the removed default tag margin', () => {
  const entries = [
    ['pages/env/index.tsx', 'Space', 'size', '[4, 4]', 'envLabels'],
    ['pages/dashboard/index.tsx', 'Space', 'size', '4', 'runtime?.queuedCount'],
    ['components/tag.tsx', 'span', 'style', 'marginInlineEnd: 4', 'tagElem'],
  ];
  for (const [file, tag, property, expected, content] of entries) {
    const ast = ts.createSourceFile(
      file,
      read(file),
      ts.ScriptTarget.Latest,
      true,
      ts.ScriptKind.TSX,
    );
    const matches = [];
    function visit(node) {
      if (
        ts.isJsxOpeningElement(node) &&
        node.tagName.getText(ast) === tag &&
        node.parent.getText(ast).includes(content)
      ) {
        const attribute = node.attributes.properties.find(
          (attr) => attr.name?.getText(ast) === property,
        );
        const initializer = attribute?.initializer;
        if (
          initializer &&
          (property === 'size'
            ? initializer.expression?.getText(ast) === expected
            : initializer.getText(ast).includes(expected))
        )
          matches.push(node);
      }
      ts.forEachChild(node, visit);
    }
    visit(ast);
    assert.ok(matches.length, file);
  }
});

test('settings compact controls shrink inside narrow panels without clipping confirmation buttons', () => {
  const css = read('pages/setting/index.less');
  assert.match(
    css,
    /\[role='tabpanel'\]\s+\.ant-space-compact\s*\{\s*max-width: 100%/,
  );
  assert.match(
    css,
    /> \.ant-input,\s*> \.ant-input-number,\s*> \.ant-select\s*\{\s*min-width: 0;\s*flex-shrink: 1/,
  );
  assert.match(css, /> \.ant-btn\s*\{\s*flex-shrink: 0/);
  assert.match(
    css,
    /\.dependence-config-wrapper\s*\{[\s\S]*?> \.ant-form\s*\{\s*min-width: 0;\s*max-width: 100%/,
  );
  assert.match(
    css,
    /@media \(max-width: 575px\)\s*\{\s*flex-direction: column;/,
  );
});
