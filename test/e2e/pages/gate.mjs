import { assertVisibleGraphics } from '../graphics.mjs';
import fs from 'node:fs/promises';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { cases as taskPages } from './tasks.mjs';
import { cases as filePages } from './files.mjs';
import { cases as servicePages } from './services.mjs';
import { randomBytes } from 'node:crypto';
import assert from 'node:assert/strict';
const { chromium } = await import(
  process.env.QL_PLAYWRIGHT
    ? pathToFileURL(process.env.QL_PLAYWRIGHT).href
    : 'playwright'
);
const root = path.resolve(
    process.env.QL_UI_OUTPUT || path.join(process.cwd(), 'ui-e2e-results'),
  ),
  base = (process.env.BASE_URL || process.env.QL_UI_BASE || '').replace(
    /\/$/,
    '',
  );
for (const dir of ['screens', 'evidence'])
  await fs.mkdir(path.join(root, dir), { recursive: true });
if (!base || !['127.0.0.1', 'localhost'].includes(new URL(base).hostname))
  throw Error('Supply the isolated loopback panel in QL_UI_BASE');
const state = process.env.QL_UI_STATE,
  passwordFile = process.env.QL_UI_PASSWORD_FILE;
if (!state || !passwordFile)
  throw Error(
    'Set private temporary paths for QL_UI_STATE and QL_UI_PASSWORD_FILE',
  );
const b = await chromium.launch({
  executablePath:
    process.env.QL_BROWSER ||
    (process.platform === 'darwin'
      ? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
      : undefined),
  headless: true,
  args: ['--disable-background-networking', '--disable-component-update'],
});
const marker = 'UI_ALL_ROUTES_OK',
  sections = process.argv.slice(2);
if (!sections.length)
  sections.push(
    'initialization',
    'login',
    'home',
    'navigation',
    '404',
    'error',
    'crontab',
    'dashboard',
    'env',
    'config',
    'script',
    'log',
    'diff',
    'subscription',
    'dependence',
  );
const results = [];
async function ctx(mobile = false, auth = true) {
  const c = await b.newContext({
    viewport: mobile
      ? { width: 390, height: 844 }
      : { width: 1440, height: 900 },
    locale: 'zh-CN',
    isMobile: mobile,
    hasTouch: mobile,
    deviceScaleFactor: mobile ? 2 : 1,
    reducedMotion: 'reduce',
    serviceWorkers: 'block',
    ...(auth ? { storageState: state } : {}),
  });
  await c.addInitScript(() => {
    localStorage.setItem('lang', 'zh');
    localStorage.setItem('qinglong_dark_theme', 'light');
  });
  await c.route('**/*', (route) => {
    const url = route.request().url();
    if (
      url.startsWith(base + '/') ||
      url.startsWith('data:') ||
      url.startsWith('blob:')
    )
      return route.continue();
    return route.abort();
  });
  return c;
}
const newPage = async (c) => {
  const pg = await c.newPage();
  pg.setDefaultTimeout(15000);
  pg.setDefaultNavigationTimeout(60000);
  return pg;
};
const ss = async (pg, n) => {
  await assertVisibleGraphics(pg);
  return pg.screenshot({
    path: path.join(root, 'screens', n + '.png'),
    animations: 'disabled',
  });
};
const button = (pg, name) =>
  pg.getByRole('button', { name, exact: true }).first();
const text = (pg, name) => pg.getByText(name, { exact: true }).first();
const dialog = (pg) => pg.getByRole('dialog').last();
const primary = (pg) => dialog(pg).locator('button.ant-btn-primary').last();
const response = (pg, route, method) =>
  pg.waitForResponse(
    (r) =>
      new URL(r.url()).pathname === route && r.request().method() === method,
    { timeout: 10000 },
  );
async function action(pg, route, method, fn) {
  const [r] = await Promise.all([response(pg, route, method), fn()]);
  assert.equal(r.status(), 200, route);
  const body = await r.json();
  assert.equal(body.code, 200, JSON.stringify(body).slice(0, 200));
  return body.data;
}
async function open(pg, route) {
  await pg.goto(base + '/' + route, { waitUntil: 'domcontentloaded' });
  await pg.locator('body').waitFor();
}
async function visible(q) {
  await q.waitFor({ state: 'visible' });
}
async function view(pg) {
  const g = await pg.evaluate(() => [
    innerWidth,
    document.documentElement.scrollWidth,
    navigator.maxTouchPoints,
  ]);
  if (g[2]) assert.ok(g[1] <= g[0] + 1, 'body overflow ' + g);
  return g;
}
async function login(pg, pass) {
  await open(pg, 'login');
  await pg.getByPlaceholder('用户名', { exact: true }).fill('ui_routes');
  await pg.getByPlaceholder('密码', { exact: true }).fill(pass);
  await pg.locator('button[type=submit]').click();
  await pg.waitForFunction(() => !!localStorage.getItem('token'));
}
const cases = {};
cases.initialization = async (pg, mob) => {
  await open(pg, 'initialization');
  await visible(button(pg, '开始安装'));
  const icons = pg.locator('.ant-steps-item-icon');
  await pg
    .locator(mob ? '.ant-steps-horizontal' : '.ant-steps-vertical')
    .waitFor();
  const positions = await icons.evaluateAll((nodes) =>
    nodes.map((el) => {
      const { x, y } = el.getBoundingClientRect();
      return { x, y };
    }),
  );
  assert.equal(positions.length, 3);
  for (let i = 1; i < positions.length; i++) {
    const axis = mob ? 'x' : 'y';
    assert(
      positions[i][axis] - positions[i - 1][axis] >= 56,
      'initialization step spacing',
    );
  }
  await ss(pg, 'initialization-overview-' + (mob ? 'mobile' : 'desktop'));
  await button(pg, '开始安装').click();
  await visible(pg.locator('form input[type=text]'));
  await ss(pg, mob ? 'initialization-mobile' : 'initialization-desktop');
  if (mob) {
    return { accountForm: true };
  }
  const pass = randomBytes(20).toString('hex') + 'aA1';
  await fs.writeFile(passwordFile, pass, { mode: 0o600 });
  await pg.locator('form input[type=text]').fill('ui_routes');
  await pg.locator('input[type=password]').nth(0).fill(pass);
  await pg.locator('input[type=password]').nth(1).fill(pass);
  await pg.locator('button[type=submit]').click();
  await visible(text(pg, '恭喜安装完成！'));
  return { installed: true };
};
cases.login = async (pg, mob) => {
  await open(pg, 'login');
  await visible(pg.locator('form'));
  const offset = await pg.evaluate(() => {
    const top = document.querySelector('img').getBoundingClientRect().top;
    const bottom = document
      .querySelector('form')
      .getBoundingClientRect().bottom;
    return Math.abs((top + bottom) / 2 - innerHeight / 2) / innerHeight;
  });
  assert(offset < 0.1, 'login group should be centered in the viewport');
  await ss(pg, 'login-overview-' + (mob ? 'mobile' : 'desktop'));
  await pg.getByPlaceholder('用户名', { exact: true }).fill('ui_routes');
  await pg
    .getByPlaceholder('密码', { exact: true })
    .fill('not-the-fixture-password');
  const wrong = response(pg, '/api/user/login', 'POST');
  await pg.locator('button[type=submit]').click();
  const rejected = await wrong;
  assert.ok((await rejected.json()).code !== 200);
  await ss(pg, 'login-' + (mob ? 'mobile' : 'desktop'));
  await login(pg, await fs.readFile(passwordFile, 'utf8'));
  if (!mob) {
    await pg.context().storageState({ path: state });
    await fs.chmod(state, 0o600);
  }
  return { invalidRejected: true, loginAccepted: true };
};
cases.home = async (pg, mob) => {
  await open(pg, '');
  await pg.waitForURL((u) => u.pathname === '/dashboard');
  await visible(text(pg, '系统资源'));
  await ss(pg, 'home-' + (mob ? 'mobile' : 'desktop'));
  return { redirected: new URL(pg.url()).pathname };
};
cases.navigation = async (pg, mob) => {
  const routes = [
    ['crontab', '定时任务'],
    ['subscription', '订阅管理'],
    ['env', '环境变量'],
    ['config', '配置文件'],
    ['script', '脚本管理'],
    ['dependence', '依赖管理'],
    ['log', '日志管理'],
    ['diff', '对比工具'],
    ['setting', '系统设置'],
    ['dashboard', '仪表盘'],
  ];
  await open(pg, '');
  await visible(text(pg, '系统资源'));
  const visited = [];
  for (const [route, title] of routes) {
    const href = pg.locator('a[href="/' + route + '"]:visible').first();
    if (mob && !(await pg.locator('.ant-drawer-open:visible').count())) {
      const toggle = pg
        .locator(
          '.ant-pro-global-header-collapsed-button:visible,[aria-label="menu-unfold"]:visible,[aria-label="menu-fold"]:visible',
        )
        .first();
      await toggle.click();
    }
    if (route === 'crontab') {
      const menuIcons = pg.locator('.ant-menu:visible [data-ql-icon]:visible');
      assert.deepEqual(
        (
          await menuIcons.evaluateAll((nodes) =>
            nodes.map((n) => n.dataset.qlIcon),
          )
        ).sort(),
        [
          'ql-icon-config',
          'ql-icon-crontab',
          'ql-icon-dependence',
          'ql-icon-diff',
          'ql-icon-env',
          'ql-icon-log',
          'ql-icon-script',
          'ql-icon-subs',
        ],
      );
      await ss(pg, 'navigation-menu-' + (mob ? 'mobile' : 'desktop'));
    }
    await href.click();
    await pg.waitForURL((u) => u.pathname === '/' + route);
    await pg.waitForFunction(
      (expected) => document.title.includes(expected),
      title,
    );
    await visible(pg.getByRole('main'));
    visited.push('/' + route);
  }
  await visible(text(pg, '系统资源'));
  await ss(pg, 'navigation-' + (mob ? 'mobile' : 'desktop'));
  return { visited };
};
cases['404'] = async (pg, mob) => {
  await open(pg, 'absent-route-ui-gate');
  await visible(text(pg, '404'));
  await ss(pg, '404-' + (mob ? 'mobile' : 'desktop'));
  await pg.getByRole('link', { name: '返回首页' }).click();
  await pg.waitForURL((u) => !u.pathname.includes('absent-route'));
  return { back: new URL(pg.url()).pathname };
};
cases.error = async (pg, mob) => {
  // Fault injection is confined to the browser health probe; never stop the panel under test.
  await pg.route('**/api/health*', (r) =>
    r.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        code: 200,
        data: { status: 'starting' },
        error: { details: 'UI_HEALTH_GATE' },
      }),
    }),
  );
  await open(pg, 'error');
  await text(pg, '服务启动超时').waitFor({ timeout: 22000 });
  await visible(text(pg, 'UI_HEALTH_GATE'));
  await ss(pg, 'error-' + (mob ? 'mobile' : 'desktop'));
  return { healthRetryTimeout: true, fault: 'browser-local health probe' };
};
cases.dashboard = async (pg, mob) => {
  await open(pg, 'dashboard');
  await visible(text(pg, '系统资源'));
  const help = pg.locator('.schedule-help-button').first();
  await help.click();
  await visible(pg.locator('.ant-popover:visible').first());
  await ss(pg, 'dashboard-' + (mob ? 'mobile' : 'desktop'));
  await help.click();
  await button(pg, '今日成功').click();
  await visible(
    pg
      .locator(
        '.ant-modal:visible,.ant-drawer-section:visible,.ant-drawer-content:visible',
      )
      .first(),
  );
  return { helpOpened: true, successDrilldown: true, viewport: await view(pg) };
};
for (const createPages of [taskPages, filePages, servicePages])
  Object.assign(
    cases,
    createPages({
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
      assert,
      marker,
    }),
  );
for (const name of sections) {
  if (!cases[name]) throw Error('unknown case ' + name);
  for (const mobile of name === 'initialization'
    ? [true, false]
    : [false, true]) {
    const c = await ctx(mobile, !['initialization', 'login'].includes(name)),
      pg = await newPage(c);
    const errors = [],
      bad = [];
    pg.on('pageerror', (e) => errors.push(e.message));
    pg.on('response', (r) => {
      if (r.status() >= 400 && r.url().startsWith(base + '/api/'))
        bad.push([new URL(r.url()).pathname, r.status()]);
    });
    let result;
    const mode = mobile ? 'mobile' : 'desktop';
    try {
      const data = await cases[name](pg, mobile);
      if (
        [
          'crontab',
          'subscription',
          'env',
          'config',
          'script',
          'dependence',
          'log',
          'diff',
        ].includes(name)
      ) {
        // Capture the ordinary page too, after the interaction screenshot.
        await open(pg, name);
        await visible(pg.getByRole('main'));
        await pg.waitForLoadState('networkidle');
        await ss(pg, name + '-overview-' + mode);
      }
      assert.equal(errors.length, 0, errors.join('; '));
      const unexpected = bad.filter(
        ([path, status]) =>
          !(
            ['initialization', 'login'].includes(name) &&
            status === 401 &&
            path === '/api/user'
          ) &&
          !(
            name === 'login' &&
            path === '/api/user/login' &&
            [400, 401].includes(status)
          ),
      );
      assert.deepEqual(unexpected, []);
      result = {
        pass: true,
        name,
        mode,
        data,
        viewport: await view(pg),
        errors,
        failedApi: bad,
      };
    } catch (e) {
      const message = String(e).slice(0, 1600);
      result = { pass: false, name, mode, message, errors, failedApi: bad };
      await fs.writeFile(
        path.join(root, 'evidence', name + '-' + mode + '-failure.txt'),
        (await pg.locator('body').ariaSnapshot()).slice(-15000),
      );
      await ss(pg, name + '-' + mode + '-failure').catch(() => {});
    }
    await fs.writeFile(
      path.join(root, 'evidence', name + '-' + mode + '.json'),
      JSON.stringify(result, null, 2),
    );
    console.log(
      name,
      mode,
      result.pass ? 'PASS' : 'FAIL ' + result.message.slice(0, 240),
    );
    results.push(result);
    await c.close();
  }
}
await b.close();
await fs.writeFile(
  path.join(root, 'results.json'),
  JSON.stringify(
    {
      total: results.length,
      passed: results.filter((r) => r.pass).length,
      results,
    },
    null,
    2,
  ),
);
if (results.some((r) => !r.pass)) process.exitCode = 1;
