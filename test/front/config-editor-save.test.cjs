const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const ts = require('typescript');
const React = require('react');

const source = ts.transpileModule(
  fs.readFileSync(
    path.join(__dirname, '../../src/pages/config/index.tsx'),
    'utf8',
  ),
  {
    fileName: 'config.tsx',
    compilerOptions: {
      target: ts.ScriptTarget.ES2020,
      module: ts.ModuleKind.CommonJS,
      jsx: ts.JsxEmit.React,
      esModuleInterop: true,
    },
  },
).outputText;

async function fixture(isPhone = false) {
  const state = [],
    effects = [],
    requests = [];
  const context = { isPhone, theme: 'light', headerStyle: {} };
  let cursor = 0,
    mounted = false,
    tree,
    editor,
    model,
    hotkey;
  const mocks = {
    react: {
      ...React,
      useState(initial) {
        const index = cursor++;
        if (!(index in state))
          state[index] = typeof initial === 'function' ? initial() : initial;
        return [
          state[index],
          (value) => {
            state[index] = value;
          },
        ];
      },
      useRef(current) {
        const index = cursor++;
        return (state[index] ??= { current });
      },
      useEffect(effect) {
        if (!mounted) effects.push(effect);
      },
    },
    'react-intl-universal': { get: (key) => key },
    antd: {
      Button: 'Button',
      Space: 'Space',
      Switch: 'Switch',
      TreeSelect: 'TreeSelect',
      message: { success() {} },
    },
    '@/utils/config': { apiPrefix: '/api/' },
    '@ant-design/pro-components/layout': { PageContainer: 'PageContainer' },
    '@/utils/http': {
      request: {
        async get(url) {
          return {
            code: 200,
            data: url.includes('/detail?') ? 'original 中文\n' : [],
          };
        },
        async post(url, body) {
          requests.push({ url, ...body });
          return { code: 200 };
        },
      },
    },
    '@monaco-editor/react': 'Monaco',
    '@uiw/react-codemirror': 'CodeMirror',
    '@umijs/max': { useOutletContext: () => context },
    '@uiw/codemirror-extensions-langs': { langs: { shell() {} } },
    '@codemirror/view': { EditorView: {} },
    'react-hotkeys-hook': {
      useHotkeys: (_keys, callback) => {
        hotkey = callback;
      },
    },
    '@/utils': { getEditorMode: () => 'shell' },
  };
  const module = { exports: {} };
  new Function('require', 'module', 'exports', 'localStorage', source)(
    (name) => {
      assert.ok(Object.hasOwn(mocks, name), `unexpected import: ${name}`);
      return mocks[name];
    },
    module,
    module.exports,
    { getItem: () => null },
  );
  const render = () => {
    cursor = 0;
    tree = module.exports.default();
    const next = tree.props.children;
    if (editor?.type !== next.type) {
      if (model) model.disposed = true;
      if (next.type === 'Monaco') {
        model = {
          value: next.props.value,
          disposed: false,
          // Monaco no longer has a model after it is unmounted.
          getValue() {
            return this.disposed ? '' : this.value;
          },
        };
        next.props.onMount?.(model);
      }
    } else if (
      next.type === 'Monaco' &&
      editor.props.value !== next.props.value
    ) {
      model.value = next.props.value;
    }
    editor = next;
  };
  render();
  mounted = true;
  effects.forEach((effect) => effect());
  await new Promise(setImmediate);
  render();
  return {
    requests,
    value: () => (editor.type === 'Monaco' ? model.value : editor.props.value),
    edit(value) {
      if (editor.type === 'Monaco') model.value = value;
      editor.props.onChange?.(value);
      render();
    },
    resize(isPhone) {
      context.isPhone = isPhone;
      render();
    },
    async save(shortcut = false) {
      if (shortcut) hotkey({ preventDefault() {} });
      else
        tree.props.extra.find((item) => item.type === 'Button').props.onClick();
      await new Promise(setImmediate);
      render();
      return requests.at(-1);
    },
  };
}

for (const saveBeforeResize of [false, true]) {
  test(`desktop content survives switching to mobile (${
    saveBeforeResize ? 'saved' : 'unsaved'
  })`, async () => {
    const view = await fixture();
    view.edit('desktop draft 中文\n');
    if (saveBeforeResize) await view.save();
    view.resize(true);
    assert.equal(view.value(), 'desktop draft 中文\n');
  });
}

test('mobile save after desktop editor unmount persists the visible content', async () => {
  const view = await fixture();
  view.resize(true);
  view.edit('mobile edit 中文\n');
  assert.deepEqual(await view.save(), {
    url: '/api/configs/save',
    name: 'config.sh',
    content: 'mobile edit 中文\n',
  });
});

test('drafts and shortcut saves survive repeated mobile/desktop switches', async () => {
  const view = await fixture(true);
  view.edit('mobile draft');
  view.resize(false);
  assert.equal(view.value(), 'mobile draft');
  view.edit('desktop draft');
  view.resize(true);
  assert.equal(view.value(), 'desktop draft');
  view.edit('latest mobile draft');
  view.resize(false);
  assert.equal(view.value(), 'latest mobile draft');
  assert.equal((await view.save(true)).content, 'latest mobile draft');
});

for (const isPhone of [false, true]) {
  test(`${
    isPhone ? 'mobile' : 'desktop'
  } saves normalize line endings and allow intentional empty files`, async () => {
    const view = await fixture(isPhone);
    view.edit('first 中文\r\nsecond\r\n');
    assert.equal((await view.save()).content, 'first 中文\nsecond\n');
    view.edit('');
    assert.equal((await view.save()).content, '');
  });
}
