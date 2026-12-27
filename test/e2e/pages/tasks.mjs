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
  async crontab(pg, mob) {
    const key =
      'UI-GATE-' + (mob ? 'PHONE' : 'DESK') + '-' + Date.now().toString(36);
    await open(pg, 'crontab');
    await button(pg, '创建任务').click();
    let d = dialog(pg);
    await d.locator('#form_in_modal_name').fill(key);
    await d.locator('#form_in_modal_command').fill('echo ' + marker);
    await d.locator('#form_in_modal_schedule').fill('0 0 1 1 *');
    await action(pg, '/api/crons', 'POST', () => primary(pg).click());
    await pg.reload();
    let row = pg.locator('.ant-table-row').filter({ hasText: key }).first();
    await visible(row);
    await row.getByRole('img', { name: 'ellipsis' }).click();
    await pg.getByRole('menuitem', { name: '编辑' }).click();
    await d.locator('#form_in_modal_name').fill(key + '-EDIT');
    await action(pg, '/api/crons', 'PUT', () => primary(pg).click());
    await pg.reload();
    row = pg
      .locator('.ant-table-row')
      .filter({ hasText: key + '-EDIT' })
      .first();
    await visible(row);
    await row.getByText('运行', { exact: true }).click();
    await action(pg, '/api/crons/run', 'PUT', () => primary(pg).click());
    await row.getByText('日志', { exact: true }).click();
    await pg
      .locator('.log-container pre')
      .filter({ hasText: marker })
      .waitFor({ timeout: 30000 });
    await ss(pg, 'crontab-' + (mob ? 'mobile' : 'desktop'));
    return { createdEditedReloaded: true, run: true, logMarker: marker };
  },
  async log(pg, mob) {
    await open(pg, 'log');
    if (mob) await pg.locator('button.file-picker-label').click();
    await button(pg, 'echo').click();
    const file = pg.getByRole('button', { name: /echo\/.*\.log$/ }).first();
    const saved = await action(pg, '/api/logs/detail', 'GET', () =>
      file.click(),
    );
    assert.ok(saved.includes(marker));
    await visible(
      pg
        .locator(mob ? '.cm-content' : '.view-lines')
        .getByText(marker, { exact: false })
        .first(),
    );
    let downloaded = false;
    if (!mob) {
      const incoming = pg.waitForEvent('download');
      const request = response(pg, '/api/logs/download', 'POST');
      await button(pg, 'cloud-download').click();
      assert.ok((await (await request).body()).toString().includes(marker));
      assert.ok((await incoming).suggestedFilename().endsWith('.log'));
      downloaded = true;
    }
    await ss(pg, 'log-' + (mob ? 'mobile' : 'desktop'));
    return { rendered: true, downloaded };
  },
  async env(pg, mob) {
    const name =
      'UI_GATE_' +
      (mob ? 'PHONE' : 'DESK') +
      '_' +
      Date.now().toString(36).toUpperCase();
    await open(pg, 'env');
    await button(pg, '创建变量').click();
    const d = dialog(pg);
    await d.getByPlaceholder('请输入环境变量名称').fill(name);
    await d.getByPlaceholder('请输入环境变量值').fill('hello');
    await d.getByPlaceholder('请输入备注').fill('验收样本');
    await action(pg, '/api/envs', 'POST', () => primary(pg).click());
    await pg.reload();
    const row = pg.locator('.ant-table-row').filter({ hasText: name }).first();
    await visible(row);
    await row.locator('[aria-label="edit"]').click();
    await d.getByPlaceholder('请输入环境变量值').fill('saved-value');
    await action(pg, '/api/envs', 'PUT', () => primary(pg).click());
    await pg.reload();
    await visible(row.getByText('saved-value', { exact: true }));
    for (const op of ['pin', 'unpin']) {
      await row.locator('[aria-label="pushpin"]').click();
      const rows = await action(pg, '/api/envs', 'GET', () =>
        action(pg, `/api/envs/${op}`, 'PUT', () => primary(pg).click()),
      );
      assert.equal(
        rows.find((item) => item.name === name)?.isPinned,
        op === 'pin' ? 1 : 0,
      );
      await pg.reload();
      await visible(row.getByText('saved-value', { exact: true }));
    }
    await ss(pg, 'env-' + (mob ? 'mobile' : 'desktop'));
    return { created: true, edited: true, persisted: 'saved-value' };
  },
});
