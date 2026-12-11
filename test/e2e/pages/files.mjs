export const cases = ({
  base,
  ss,
  text,
  button,
  dialog,
  primary,
  response,
  action,
  open,
  visible,
  view,
  delay,
  assert,
}) => {
  const tag = (k, m) =>
    k +
    '_' +
    (m ? 'MOBILE' : 'DESKTOP') +
    '_' +
    Date.now().toString(36).toUpperCase();
  const filename = '/api/configs/detail';
  const getConfig = (pg) =>
    pg.waitForResponse(
      (r) =>
        new URL(r.url()).pathname === filename &&
        new URL(r.url()).searchParams.get('path') === 'config.sh',
    );
  const saveButton = (pg) =>
    pg.getByRole('button', { name: /^保\s*存$/ }).first();
  async function input(pg, ed, line, append) {
    await visible(ed);
    await ed.focus();
    if (append) {
      await pg.keyboard.press('Control+End');
      await pg.keyboard.press('Meta+ArrowDown');
      await pg.keyboard.press('End');
      await pg.keyboard.press('Enter');
    }
    await pg.keyboard.insertText(line);
  }
  const monaco = '.monaco-editor .inputarea';
  async function scriptAction(pg, m, name, icon) {
    if (m) {
      await button(pg, 'ellipsis').click();
      await pg.getByRole('menuitem', { name }).click();
    } else await button(pg, icon).click();
  }
  return {
    async config(pg, m) {
      const mark = '# ' + tag('UI_CONFIG', m);
      let [r] = await Promise.all([getConfig(pg), open(pg, 'config')]);
      const original = (await r.json()).data;
      assert.ok(original.length > 20);
      const ed = pg.locator(m ? '.cm-content' : monaco).first();
      const sw = pg.getByRole('switch', { name: '自动换行' });
      await sw.click();
      const wrap = await sw.getAttribute('aria-checked');
      await input(pg, ed, mark, true);
      await action(pg, '/api/configs/save', 'POST', () =>
        saveButton(pg).click(),
      );
      [r] = await Promise.all([getConfig(pg), pg.reload()]);
      const after = (await r.json()).data;
      assert.ok(after.includes(mark));
      assert.equal(after.replace(mark, '').trimEnd(), original.trimEnd());
      await visible(sw);
      assert.equal(await sw.getAttribute('aria-checked'), wrap);
      await ss(pg, 'config-' + (m ? 'mobile' : 'desktop'));
      return {
        savedComment: mark,
        priorContentsPreserved: true,
        wordWrapPersisted: wrap,
      };
    },
    async diff(pg, m) {
      const [r] = await Promise.all([getConfig(pg), open(pg, 'diff')]);
      const original = (await r.json()).data;
      if (!m) {
        const mark = '# ' + tag('UI_DIFF', false);
        await input(
          pg,
          pg.locator('.monaco-diff-editor .modified .inputarea').first(),
          mark,
          true,
        );
        await action(pg, '/api/configs/save', 'POST', () =>
          saveButton(pg).click(),
        );
        const [r2] = await Promise.all([getConfig(pg), pg.reload()]);
        const stored = (await r2.json()).data;
        assert.ok(stored.includes(mark));
        assert.equal(stored.replace(mark, '').trimEnd(), original.trimEnd());
      }
      await pg.getByRole('combobox').click();
      const opt = pg
        .locator('.ant-select-item-option')
        .filter({ hasNotText: 'config.sample.sh' })
        .first();
      await visible(opt);
      const label = await opt.innerText();
      const changed = pg.waitForResponse(
        (r) =>
          r.url().includes('/api/configs/detail?') &&
          !r.url().endsWith('config.sh'),
      );
      await opt.click();
      assert.equal((await (await changed).json()).code, 200);
      const actual = await pg.locator('.ant-form-text').innerText();
      assert.notEqual(actual, 'config.sh');
      if (m) {
        const table = pg.getByRole('table').first();
        await visible(table);
        await visible(table.getByText('sample/' + label, { exact: true }));
        await visible(table.getByText(actual, { exact: true }));
      } else {
        await visible(pg.locator('.monaco-diff-editor').first());
      }
      await ss(pg, 'diff-' + (m ? 'mobile' : 'desktop'));
      return { savedOnDesktop: !m, selectedSample: label, target: actual };
    },
    async script(pg, m) {
      const name = tag('uigate', m).toLowerCase() + '.sh',
        line = 'echo ' + tag('UI_SCRIPT', m);
      await open(pg, 'script');
      await scriptAction(pg, m, '创建', 'plus');
      await dialog(pg).getByPlaceholder('请输入文件名').fill(name);
      const ready = response(pg, '/api/scripts/detail', 'GET');
      await action(pg, '/api/scripts', 'POST', () => primary(pg).click());
      assert.equal((await (await ready).json()).data, '');
      await input(
        pg,
        pg.locator(m ? '.cm-content' : monaco).first(),
        line,
        false,
      );
      await action(pg, '/api/scripts', 'PUT', () =>
        m ? scriptAction(pg, true, '保存', '') : saveButton(pg).click(),
      );
      await pg.reload();
      if (m) await pg.locator('button.file-picker-label').click();
      const content = await action(pg, '/api/scripts/detail', 'GET', () =>
        button(pg, name).click(),
      );
      assert.equal(content.trimEnd(), line);
      await visible(
        pg
          .locator(m ? '.cm-content' : '.view-lines')
          .getByText(line, { exact: false })
          .first(),
      );
      const history = pg
        .getByRole('button', { name: /history|历史版本/ })
        .first();
      await history.click();
      await visible(
        pg
          .locator('.ant-drawer-content:visible,.ant-drawer-section:visible')
          .first(),
      );
      await ss(pg, 'script-' + (m ? 'mobile' : 'desktop'));
      return { created: name, editedAndReloaded: true, historyOpened: true };
    },
  };
};
