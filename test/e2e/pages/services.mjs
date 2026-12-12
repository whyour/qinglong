export const cases = ({
  base,
  ss,
  text,
  button,
  dialog,
  primary,
  action,
  response,
  open,
  visible,
  view,
  delay,
  assert,
  marker,
}) => ({
  async subscription(pg, m) {
    const mode = m ? 'mobile' : 'desktop',
      alias = 'uigate_' + mode + '_' + Date.now().toString(36),
      file = 'ui_gate_' + alias + '.sh';
    const name = 'UI-SUB-' + alias,
      url = 'http://127.0.0.1:18083/gate/' + file;
    await open(pg, 'subscription');
    await button(pg, '创建订阅').click();
    const d = dialog(pg);
    await d.locator('#form_in_modal_name').fill(name);
    await d.getByText('单文件', { exact: true }).click();
    await d.locator('#form_in_modal_url').fill(url);
    const generated = await d.locator('#form_in_modal_alias').inputValue();
    assert.ok(generated);
    await d.locator('#form_in_modal_schedule').fill('0 0 1 1 *');
    for (const selector of [
      '#form_in_modal_autoAddCron',
      '#form_in_modal_autoDelCron',
    ]) {
      const sw = d.locator(selector);
      if ((await sw.getAttribute('aria-checked')) === 'true') await sw.click();
    }
    await action(pg, '/api/subscriptions', 'POST', () => primary(pg).click());
    await pg.reload();
    const row = pg.locator('.ant-table-row').filter({ hasText: name }).first();
    await visible(row);
    await row.getByText('运行', { exact: true }).click();
    await action(pg, '/api/subscriptions/run', 'PUT', () =>
      primary(pg).click(),
    );
    await row.getByText('日志', { exact: true }).click();
    const log = pg.locator('.log-container pre');
    await log.filter({ hasText: file }).waitFor({ timeout: 40000 });
    await log
      .filter({ hasText: /结束|执行完成|完成/ })
      .waitFor({ timeout: 60000 });
    await ss(pg, 'subscription-' + mode);
    const logText = await log.innerText();
    assert.ok(!/下载失败|更新失败|拉取失败/.test(logText), logText.slice(-400));
    const savedFile = 'raw_' + generated + '.sh';
    const artifact = await pg.evaluate(async (file) => {
      const r = await fetch(
        'api/scripts/detail?file=' + encodeURIComponent(file),
        {
          headers: { Authorization: 'Bearer ' + localStorage.getItem('token') },
        },
      );
      return (await r.json()).data;
    }, savedFile);
    assert.ok(artifact.includes('echo UI_SUBSCRIPTION_FILE_OK'));
    return {
      url,
      alias: generated,
      savedFile,
      downloadedScriptContentVerified: true,
      createdAndReloaded: true,
      runLogCompleted: true,
    };
  },
  async dependence(pg, m) {
    const mode = m ? 'mobile' : 'desktop',
      name = 'ui-gate-fixture-' + mode,
      tab = () => pg.getByRole('tab', { name: 'Python3' });
    await open(pg, 'dependence');
    await tab().click();
    await button(pg, '创建依赖').click();
    const d = dialog(pg);
    await d.locator('#dependence_modal_name').fill(name);
    await d.locator('#dependence_modal_remark').fill('本地离线 wheel 验收');
    await action(pg, '/api/dependencies', 'POST', () => primary(pg).click());
    const row = pg.locator('.ant-table-row').filter({ hasText: name }).first();
    await visible(row);
    await row.getByText('已安装', { exact: true }).waitFor({ timeout: 70000 });
    await pg.reload();
    await tab().click();
    await visible(row.getByText('已安装', { exact: true }));
    await row.getByRole('img', { name: 'file-text' }).click();
    const log = pg.locator('.log-container pre');
    await log
      .filter({
        hasText: /Successfully installed|Requirement already satisfied/,
      })
      .waitFor({ timeout: 16000 });
    await ss(pg, 'dependence-' + mode);
    return {
      package: name,
      source: 'offline wheelhouse',
      installedAndReloaded: true,
      installLogVerified: true,
    };
  },
});
