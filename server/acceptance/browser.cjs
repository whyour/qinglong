// Real browser and panel. The only fake network endpoints are the webhook and raw file origin.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { execFileSync } = require('node:child_process');
const { gunzipSync } = require('node:zlib');
const { chromium } = require(process.env.QL_PLAYWRIGHT || 'playwright');
const [cid, port, out] = process.argv.slice(2);
const base = 'http://127.0.0.1:' + Number(port);
const pass = process.env.QL_TEST_PASS;
const user = 'isolated';
const results = [];
assert(/^[a-f0-9]{64}$/.test(cid) && pass && process.env.QL_ACCEPTANCE);
const docker = (...args) =>
  execFileSync('docker', ['--context', 'desktop-linux', ...args], {
    encoding: 'utf8',
  }).trim();
assert.equal(
  docker('inspect', '-f', '{{index .Config.Labels "ql.run"}}', cid),
  process.env.QL_ACCEPTANCE,
);
const inside = (...args) => docker('exec', cid, ...args);

async function main() {
  let browser, context, pg;
  async function session() {
    const storageState = context ? await context.storageState() : undefined;
    if (browser) await browser.close();
    browser = await chromium.launch({
      executablePath: process.env.QL_CHROME,
      headless: true,
      args: [
        '--disable-gpu',
        '--disable-extensions',
        '--disable-background-networking',
        '--no-proxy-server',
      ],
    });
    context = await browser.newContext({
      storageState,
      locale: 'zh-CN',
      acceptDownloads: true,
      serviceWorkers: 'block',
      viewport: { width: 1440, height: 900 },
    });
    await context.route('**/*', (r) =>
      r
        .request()
        .url()
        .startsWith(base + '/')
        ? r.continue()
        : r.abort(),
    );
    pg = await context.newPage();
    pg.setDefaultTimeout(12000);
    pg.setDefaultNavigationTimeout(35000);
  }
  try {
    await session();
    const visit = (route) =>
      pg.goto(base + '/' + route, { waitUntil: 'domcontentloaded' });
    const button = (s, loc = pg) =>
      loc
        .getByRole('button', {
          name: new RegExp('^' + [...s].join('\\s*') + '$'),
        })
        .first();
    const modal = () => pg.getByRole('dialog').last();
    const primary = () =>
      modal().locator('button.ant-btn-primary').last().click();
    const tableRow = (s) =>
      pg.locator('.ant-table-row').filter({ hasText: s }).first();
    const wait = (route, method) =>
      pg.waitForResponse(
        (r) =>
          new URL(r.url()).pathname === '/api/' + route &&
          r.request().method() === method,
        { timeout: 25000 },
      );
    async function action(route, method, fn, expected = 200) {
      const [response] = await Promise.all([wait(route, method), fn()]);
      const body = await response.json();
      assert.equal(
        response.status(),
        200,
        method +
          ' ' +
          route +
          ' HTTP ' +
          response.status() +
          ' ' +
          String(body.message).slice(0, 100),
      );
      assert.equal(
        body.code,
        expected,
        route + ' code ' + body.code + ' ' + String(body.message).slice(0, 100),
      );
      return body.data;
    }
    async function persisted(field, expected) {
      await field.waitFor();
      await pg.waitForFunction(
        ([el, value]) => el.value === value,
        [await field.elementHandle(), expected],
      );
      assert.equal(await field.inputValue(), expected);
    }
    const pane = () => pg.getByRole('tabpanel', { name: /./ });
    async function settings(label) {
      await visit('setting');
      await pg.getByRole('tab', { name: label, exact: true }).click();
    }
    async function test(name, fn) {
      let entry = { name, ok: false };
      const start = Date.now();
      try {
        entry.check = await fn();
        entry.ok = true;
        if (
          ![
            'initialization',
            'login',
            'logout',
            'negative-login',
            'backup',
          ].includes(name)
        )
          await pg.screenshot({
            path: path.join(out, name + '.png'),
            animations: 'disabled',
          });
      } catch (e) {
        entry.ok = false;
        if (name.startsWith('task-') || name === 'subscription')
          entry.tail = (
            await pg
              .locator('.log-container pre')
              .first()
              .innerText({ timeout: 500 })
              .catch(() => '-')
          ).slice(-290);
        entry.failure = String(e.message)
          .replaceAll(pass, '[redacted]')
          .slice(0, 330);
      }
      entry.ms = Date.now() - start;
      results.push(entry);
      fs.writeFileSync(
        path.join(out, 'browser.json'),
        JSON.stringify({ browser: browser.version(), results }, null, 2) + '\n',
      );
      console.log(name, entry.ok ? 'OK' : entry.failure);
      if (!entry.ok) process.exitCode = 1;
      return entry.ok;
    }
    const token = () => pg.evaluate(() => localStorage.getItem('token'));
    const get = (route, t) =>
      pg.request.get(base + '/api/' + route, {
        headers: {
          'X-Platform': 'desktop',
          ...(t ? { Authorization: 'Bearer ' + t } : {}),
        },
        maxRedirects: 0,
      });
    async function login(wrong = false) {
      await visit('login');
      await pg.getByPlaceholder('用户名', { exact: true }).fill(user);
      await pg
        .getByPlaceholder('密码', { exact: true })
        .fill(wrong ? 'wrong-pass' : pass);
      await action(
        'user/login',
        'POST',
        () => pg.locator('button[type=submit]').click(),
        wrong ? 400 : 200,
      );
      if (wrong) {
        assert(!(await token()));
        return 'wrong password denied';
      }
      await pg.waitForFunction(() => !!localStorage.getItem('token'));
      const account = await (await get('user', await token())).json();
      assert.equal(account.data.username, user);
      return 'verified account';
    }
    if (
      !(await test('initialization', async () => {
        await visit('initialization');
        await button('开始安装').click();
        await pg.locator('form input[type=text]').fill(user);
        for (const i of [0, 1])
          await pg.locator('input[type=password]').nth(i).fill(pass);
        await action('user/init', 'PUT', () =>
          pg.locator('button[type=submit]').click(),
        );
        await pg.getByText('恭喜安装完成！', { exact: true }).waitFor();
        return 'created';
      }))
    )
      return;
    await test('negative-login', async () => {
      assert.equal((await get('crons')).status(), 401);
      return login(true);
    });
    if (!(await test('login', () => login()))) return;
    await test('environment', async () => {
      await visit('env');
      await button('创建变量').click();
      await modal().getByPlaceholder('请输入环境变量名称').fill('UI_SAMPLE');
      const value = () => modal().getByPlaceholder('请输入环境变量值');
      await value().fill('initial');
      await modal().getByPlaceholder('请输入备注').fill('synthetic fixture');
      await action('envs', 'POST', primary);
      await pg.reload();
      const row = tableRow('UI_SAMPLE');
      await row.locator('[aria-label="edit"]').click();
      await value().fill('stored');
      await action('envs', 'PUT', primary);
      await pg.reload();
      await row.getByText('stored', { exact: true }).waitFor();
      return 'created, changed and reloaded';
    });
    for (const suffix of ['js', 'ts']) {
      if (suffix === 'ts') await session();
      await test('task-' + suffix, async () => {
        await visit('crontab');
        await button('创建任务').click();
        const key = 'Smoke-' + suffix;
        await modal().locator('#form_in_modal_name').fill(key);
        await modal()
          .locator('#form_in_modal_command')
          .fill('task sample.' + suffix);
        await modal().locator('#form_in_modal_schedule').fill('0 0 1 1 *');
        await action('crons', 'POST', primary);
        await pg.reload();
        const row = tableRow(key);
        await row.getByText('运行', { exact: true }).click();
        await action('crons/run', 'PUT', primary);
        await row.getByText('日志', { exact: true }).click();
        const marker = 'SCRIPT_OK_' + suffix + '_stored';
        await pg
          .locator('.log-container pre')
          .filter({ hasText: marker })
          .waitFor({ timeout: 30000 });
        return marker;
      });
    }
    await test('logs', async () => {
      await visit('log');
      await pg
        .getByRole('button', { name: /sample/ })
        .first()
        .click();
      const file = pg.getByRole('button', { name: /.*\/.*\.log$/ }).first();
      const content = await action('logs/detail', 'GET', () => file.click());
      assert.match(content, /SCRIPT_OK_(js|ts)_stored/);
      await pg
        .locator('.view-lines')
        .getByText(/SCRIPT_OK_/)
        .first()
        .waitFor();
      const [download, response] = await Promise.all([
        pg.waitForEvent('download'),
        wait('logs/download', 'POST'),
        button('cloud-download').click(),
      ]);
      assert.match(
        (await response.body()).toString(),
        /SCRIPT_OK_(js|ts)_stored/,
      );
      assert.match(
        fs.readFileSync(await download.path(), 'utf8'),
        /SCRIPT_OK_(js|ts)_stored/,
      );
      return 'rendered and downloaded log';
    });
    await test('dependency', async () => {
      await visit('dependence');
      const linux = () => pg.getByRole('tab', { name: 'Linux' }).click();
      await linux();
      await button('创建依赖').click();
      await modal().locator('#dependence_modal_name').fill('bash');
      await action('dependencies', 'POST', primary);
      const row = tableRow('bash');
      await row
        .getByText('已安装', { exact: true })
        .waitFor({ timeout: 25000 });
      await pg.reload();
      await linux();
      await row.getByText('已安装', { exact: true }).waitFor();
      await row.getByRole('img', { name: 'file-text' }).click();
      await pg
        .locator('.log-container pre')
        .filter({ hasText: /跳过安装|Skipping installation/i })
        .waitFor();
      return 'preinstalled bash, install skipped';
    });
    await session();
    await test('subscription', async () => {
      await visit('subscription');
      await button('创建订阅').click();
      await modal().locator('#form_in_modal_name').fill('Smoke-sub');
      await modal().getByText('单文件', { exact: true }).click();
      await modal()
        .locator('#form_in_modal_url')
        .fill('http://127.0.0.1:18083/gate/verify.sh');
      const alias = await modal().locator('#form_in_modal_alias').inputValue();
      assert(alias);
      await modal().locator('#form_in_modal_schedule').fill('0 0 1 1 *');
      for (const id of ['autoAddCron', 'autoDelCron']) {
        const sw = modal().locator('#form_in_modal_' + id);
        if ((await sw.getAttribute('aria-checked')) === 'true')
          await sw.click();
      }
      await action('subscriptions', 'POST', primary);
      await pg.reload();
      const row = tableRow('Smoke-sub');
      await row.getByText('运行', { exact: true }).click();
      await action('subscriptions/run', 'PUT', primary);
      await row.getByText('日志', { exact: true }).click();
      await pg
        .locator('.log-container pre')
        .filter({ hasText: 'verify.sh' })
        .filter({ hasText: /结束|完成/ })
        .waitFor({ timeout: 40000 });
      const doc = await (
        await get(
          'scripts/detail?file=' + encodeURIComponent('raw_' + alias + '.sh'),
          await token(),
        )
      ).json();
      assert(dataContains(doc, 'UI_SUBSCRIPTION_FILE_OK'));
      return 'downloaded raw subscription, matching content';
    });
    function dataContains(body, marker) {
      return typeof body.data === 'string' && body.data.includes(marker);
    }
    await test('notification', async () => {
      await settings('通知设置');
      const c = pane().getByRole('combobox').first();
      await c.click();
      await pg.keyboard.press('End');
      const custom = pg.getByText('自定义通知', { exact: true }).last();
      for (let i = 0; i < 32 && !(await custom.count()); i++)
        await pg.keyboard.press('ArrowDown');
      await custom.click();
      async function select(name, s) {
        await pg.getByRole('combobox', { name }).click();
        await pg
          .locator('[class*="select-item-option-content"]')
          .getByText(s, { exact: true })
          .or(pg.getByText(s, { exact: true }))
          .last()
          .click();
      }
      await select(/webhookMethod/, 'GET');
      await select(/webhookContentType/, 'text/plain');
      const field = pg.getByRole('textbox', { name: /webhookUrl/ });
      const url = 'http://127.0.0.1:18083/hook?title=$title';
      await field.fill(url);
      await action('user/notification', 'PUT', () => button('保存').click());
      await settings('通知设置');
      await persisted(field, url);
      await settings('通知日志');
      await pg
        .getByRole('row')
        .filter({ hasText: /webhook/i })
        .filter({ hasText: '成功' })
        .first()
        .waitFor();
      assert.match(inside('cat', '/tmp/hooks'), /200/);
      return 'delivered locally and audited';
    });
    await test('settings', async () => {
      await settings('其他设置');
      const field = pane()
        .locator('.ant-form-item')
        .filter({ has: pg.locator('label').filter({ hasText: '面板标题' }) })
        .first();
      await field.getByRole('textbox').fill('Synthetic panel');
      await action('system/config/panel-title', 'PUT', () =>
        button('确认', field).click(),
      );
      await settings('其他设置');
      await persisted(field.getByRole('textbox'), 'Synthetic panel');
      return 'panel title persisted';
    });
    await session();
    await test('logout', async () => {
      await visit('setting');
      const prev = await token();
      await pg.locator('.side-menu-user-wrapper:visible').first().hover();
      if (!(await pg.getByText('退出登录', { exact: true }).isVisible()))
        await pg.locator('.side-menu-user-wrapper:visible').first().click();
      await action('user/logout', 'POST', () =>
        pg.getByText('退出登录', { exact: true }).click(),
      );
      await pg.waitForFunction(() => !localStorage.getItem('token'));
      assert.equal((await get('user', prev)).status(), 401);
      return 'revoked';
    });
    await test('notification-500', async () => {
      inside('touch', '/tmp/reject');
      try {
        await context.clearCookies();
        await pg.evaluate(() => localStorage.removeItem('token'));
        await login();
        await settings('通知日志');
        await pg
          .getByRole('row')
          .filter({ hasText: /webhook/i })
          .filter({ hasText: '失败' })
          .first()
          .waitFor();
        assert.match(inside('cat', '/tmp/hooks'), /500/);
        return 'login succeeded, injected 500 audited';
      } finally {
        inside('unlink', '/tmp/reject');
      }
    });
    await session();
    await test('backup', async () => {
      await settings('其他设置');
      await button('备份').click();
      await modal().getByRole('checkbox', { name: '脚本文件' }).check();
      const [download] = await Promise.all([
        pg.waitForEvent('download', { timeout: 40000 }),
        button('开始备份', modal()).click(),
      ]);
      const buf = fs.readFileSync(await download.path());
      assert(gunzipSync(buf).includes(Buffer.from('ORIGINAL_CONTENT')));
      const file = '/ql/data/scripts/restore.sh';
      inside('sh', '-ec', 'echo CHANGED > ' + file);
      assert.equal(inside('cat', file), 'CHANGED');
      await action('system/data/import', 'PUT', () =>
        pane().locator('input[type=file]').setInputFiles({
          name: 'data.tgz',
          mimeType: 'application/gzip',
          buffer: buf,
        }),
      );
      await modal()
        .getByText(/备份数据上传成功/)
        .first()
        .waitFor();
      await action('update/data', 'PUT', () => button('重启', modal()).click());
      inside(
        'sh',
        '-ec',
        'for i in $(seq 1 100); do grep -q ORIGINAL_CONTENT ' +
          file +
          ' && curl -fs --noproxy "*" http://127.0.0.1:5700/api/system >/dev/null && exit 0; sleep .5; done; exit 1',
      );
      assert.equal(inside('cat', file), 'echo ORIGINAL_CONTENT');
      // A delayed restart refresh may interrupt the old page. Verify login
      // independently, without carrying over cookies or local storage.
      await browser.close();
      browser = undefined;
      context = undefined;
      await session();
      await login();
      return {
        bytes: buf.length,
        changedBeforeUpload: true,
        restored: true,
        login: true,
      };
    });
  } finally {
    await browser?.close();
  }
}
main().catch((e) => {
  console.error(e.message.replaceAll(pass, '[redacted]').slice(0, 240));
  process.exitCode = 1;
});
