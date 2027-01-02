import { assertVisibleGraphics, routePanelRequest } from '../graphics.mjs';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { createHmac, randomBytes } from 'node:crypto';
const { chromium, devices } = await import(
  process.env.PLAYWRIGHT_MODULE || 'playwright'
);
const opts = process.argv.slice(2),
  name = opts[0] || 'inventory',
  base = process.env.PANEL_URL;
const out =
  process.env.E2E_OUTPUT_DIR || path.dirname(fileURLToPath(import.meta.url));
await fs.mkdir(out, { recursive: true });
const origin = new URL(base);
assert.equal(origin.hostname, '127.0.0.1');
const temp =
  process.env.E2E_STATE_DIR ||
  path.join(os.tmpdir(), 'ql-settings-e2e-' + origin.port);
await fs.mkdir(temp, { recursive: true, mode: 0o700 });
const account = path.join(temp, 'test-account.json');
const browser = await chromium.launch({
  ...(process.env.BROWSER_EXECUTABLE
    ? { executablePath: process.env.BROWSER_EXECUTABLE }
    : { channel: process.env.BROWSER_CHANNEL || 'chrome' }),
  headless: true,
});
const mobile = name.startsWith('mobile');
const ctx = await browser.newContext(
  mobile
    ? { ...devices['Pixel 7'], locale: 'zh-CN', timezoneId: 'UTC' }
    : {
        viewport: { width: 1440, height: 900 },
        locale: 'zh-CN',
        timezoneId: 'UTC',
      },
);
const p = await ctx.newPage();
p.setDefaultTimeout(12000);
p.setDefaultNavigationTimeout(45000);
let device;
let hits = [],
  errors = [],
  results = [];
p.on('pageerror', (e) => errors.push(e.message));
await ctx.route('**/*', (route) => routePanelRequest(route, base));
const tabs = [
  '安全设置',
  '应用设置',
  '通知设置',
  '系统日志',
  '登录日志',
  '通知日志',
  '客户端 IP',
  '依赖设置',
  '其他设置',
  '关于',
];
const pane = () => p.getByRole('tabpanel', { name: /./ });
const rex = (s) =>
  new RegExp(
    '^' +
      [...s].map((x) => x.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('\\s*') +
      '$',
  );
const button = (s, loc = p) => loc.getByRole('button', { name: rex(s) });
const field = (s) =>
  pane()
    .locator('.ant-form-item')
    .filter({ has: p.locator('label').filter({ hasText: s }) })
    .first();
const txt = async (loc, s) => {
  await loc.getByText(s, { exact: false }).first().waitFor();
};
const ack = async (action, sub, method = 'PUT', expectedBody) => {
  const [request] = await Promise.all([
    p.waitForRequest(
      (r) => new URL(r.url()).pathname.endsWith(sub) && r.method() === method,
      { timeout: 28000 },
    ),
    action(),
  ]);
  if (expectedBody) assert.deepEqual(request.postDataJSON(), expectedBody);
  const response = await request.response();
  assert.ok(response?.ok(), 'HTTP ' + sub);
  const result = await response.json();
  assert.equal(result.code, 200, 'API ' + sub + ' got ' + result.code);
  return result.data;
};
const activate = (locator) => (mobile ? locator.tap() : locator.click());
async function swipe(x, y, dx, dy) {
  // CDP dispatchTouchEvent leaves screenX at zero in headless Chromium.
  // Tabs track screen coordinates. Keep native input for vertical scrolling.
  if (dx) {
    await p.evaluate(
      async ({ x, y, dx, dy }) => {
        const target = document.elementFromPoint(x, y);
        if (!target) throw Error('Swipe starts outside the viewport');
        const send = (type, clientX, clientY) => {
          const touch = new Touch({
            identifier: 1,
            target,
            clientX,
            clientY,
            screenX: window.screenX + clientX,
            screenY: window.screenY + clientY,
            pageX: window.scrollX + clientX,
            pageY: window.scrollY + clientY,
          });
          const active = type === 'touchend' ? [] : [touch];
          target.dispatchEvent(
            new TouchEvent(type, {
              bubbles: true,
              cancelable: true,
              composed: true,
              touches: active,
              targetTouches: active,
              changedTouches: [touch],
            }),
          );
        };
        send('touchstart', x, y);
        for (let k = 1; k <= 8; k++) {
          await new Promise((resolve) => setTimeout(resolve, 36));
          // Ease out to finish the drag without flinging past the target.
          const progress = 1 - (1 - k / 8) ** 2;
          send('touchmove', x + dx * progress, y + dy * progress);
        }
        send('touchend', x + dx, y + dy);
      },
      { x, y, dx, dy },
    );
    return;
  }
  const cd = await ctx.newCDPSession(p);
  try {
    await cd.send('Input.dispatchTouchEvent', {
      type: 'touchStart',
      touchPoints: [{ x, y }],
    });
    for (let k = 1; k <= 7; k++) {
      await cd.send('Input.dispatchTouchEvent', {
        type: 'touchMove',
        touchPoints: [{ x: x + (k * dx) / 7, y: y + (k * dy) / 7 }],
      });
      await p.waitForTimeout(36);
    }
    // Finish the drag slowly so inertia does not move the next tap target.
    await cd.send('Input.dispatchTouchEvent', {
      type: 'touchMove',
      touchPoints: [{ x: x + dx + Math.sign(dx), y: y + dy + Math.sign(dy) }],
    });
    await cd.send('Input.dispatchTouchEvent', {
      type: 'touchEnd',
      touchPoints: [],
    });
  } finally {
    await cd.detach();
  }
}
async function touchTab(target) {
  const clip = p.getByRole('tablist').locator('.ant-tabs-nav-wrap');
  await clip.scrollIntoViewIfNeeded();
  for (let i = 0; i < 15; i++) {
    // rc-tabs disables transitions while its swipe is still moving the strip.
    await clip
      .locator('.ant-tabs-nav-list:not([style*="transition: none"])')
      .waitFor();
    const point = await target.evaluate((el) => {
      const r = el.getBoundingClientRect();
      const clip = el.closest('.ant-tabs-nav-wrap').getBoundingClientRect();
      const left = Math.max(r.left, clip.left + 1);
      const right = Math.min(r.right, clip.right - 1);
      const x = (left + right) / 2;
      const y = (r.top + r.bottom) / 2;
      if (
        right - left >= Math.min(16, r.width / 2) &&
        el.contains(document.elementFromPoint(x, y))
      ) {
        return { x, y, travel: 0 };
      }
      const direction =
        r.left + r.width / 2 > clip.left + clip.width / 2 ? 1 : -1;
      return {
        x: clip.left + clip.width * (direction > 0 ? 0.8 : 0.2),
        y: clip.top + clip.height / 2,
        travel: -direction * clip.width * 0.45,
      };
    });
    if (!point.travel) {
      await p.touchscreen.tap(point.x, point.y);
      return;
    }
    await swipe(point.x, point.y, point.travel, 0);
  }
  throw Error(
    'Could not bring settings tab into the touch viewport: ' +
      (await target.textContent()),
  );
}
async function tab(label, { waitForConfig = true } = {}) {
  const t = p.getByRole('tab', { name: label, exact: true });
  await t.waitFor({ state: 'attached' });
  const wasActive = (await t.getAttribute('aria-selected')) === 'true';
  const fetches = {
    其他设置: '/api/system/config',
    依赖设置: '/api/system/config',
  };
  const requested =
    waitForConfig && fetches[label] && !wasActive
      ? p.waitForResponse(
          (r) =>
            new URL(r.url()).pathname === fetches[label] &&
            r.request().method() === 'GET',
          { timeout: 18000 },
        )
      : null;
  if (!wasActive) {
    if (mobile) await touchTab(t);
    else await t.click();
  }
  if (requested) {
    const r = await requested;
    await r.finished();
    await p.evaluate(
      () =>
        new Promise((y) =>
          requestAnimationFrame(() => requestAnimationFrame(y)),
        ),
    );
  }
  await p
    .getByRole('tab', { name: label, exact: true, selected: true })
    .waitFor();
  await p.getByRole('tabpanel', { name: label, exact: true }).waitFor();
}
async function login(user, pass) {
  await p.goto(base + '/login', { waitUntil: 'domcontentloaded' });
  await p.getByPlaceholder('用户名', { exact: true }).fill(user);
  await p.getByPlaceholder('密码', { exact: true }).fill(pass);
  await activate(p.locator('button[type=submit]'));
  await p.waitForFunction(() => Boolean(localStorage.getItem('token')));
}
async function install() {
  let ac;
  try {
    ac = JSON.parse(await fs.readFile(account));
  } catch {
    ac = {
      user: 'settings_fixture',
      pass: randomBytes(24).toString('hex') + 'Aa9',
    };
    await fs.writeFile(account, JSON.stringify(ac), { mode: 0o600 });
  }
  await p.goto(base + '/setting', { waitUntil: 'domcontentloaded' });
  await p.evaluate(() => localStorage.setItem('lang', 'zh'));
  if (
    await p.request
      .get(base + '/api/system')
      .then((x) => x.json())
      .then((j) => !j.data.isInitialized)
  ) {
    await p.goto(base + '/initialization', { waitUntil: 'domcontentloaded' });
    await activate(button('开始安装'));
    await p.getByPlaceholder('用户名', { exact: true }).fill(ac.user);
    await p.getByPlaceholder('密码', { exact: true }).fill(ac.pass);
    await p.getByPlaceholder(/确认密码|重复密码/).fill(ac.pass);
    await activate(p.locator('button[type=submit]'));
    await p.waitForFunction(
      async () =>
        await fetch('/api/system')
          .then((x) => x.json())
          .then((j) => j.data.isInitialized),
    );
  }
  await login(ac.user, ac.pass);
  await p.goto(base + '/setting', { waitUntil: 'domcontentloaded' });
  await tab('安全设置');
  return ac;
}
async function step(s, fn) {
  if (process.env.E2E_MATCH && !new RegExp(process.env.E2E_MATCH).test(s))
    return;
  try {
    if (name === 'mobile-actions') {
      await p.goto(base + '/setting', { waitUntil: 'domcontentloaded' });
      await p.getByRole('tab', { name: '安全设置' }).waitFor();
    }
    await fn();
    results.push({ s, ok: true });
    process.stdout.write('PASS ' + s + '\n');
  } catch (e) {
    results.push({ s, ok: false, error: String(e.message).slice(0, 3000) });
    if (s.includes('clear isolated') || s.includes('IP diagnose and modes')) {
      const cache = s.includes('clear isolated');
      const tabName = cache ? '依赖设置' : '客户端 IP';
      const target = cache
        ? field('清除依赖缓存').locator('button')
        : p
            .getByRole('tabpanel', { name: tabName })
            .locator('button')
            .filter({ hasText: '重新诊断' });
      const states = await Promise.all(
        (
          await target.all()
        ).map(async (button) => ({
          accessible: await button.ariaSnapshot(),
          visible: await button.isVisible(),
          disabled: await button.isDisabled(),
          loading: await button.evaluate((el) =>
            el.classList.contains('ant-btn-loading'),
          ),
        })),
      );
      await fs.writeFile(
        path.join(out, name + '-failure-' + results.length + '.json'),
        JSON.stringify(
          {
            tabSelected: await p
              .getByRole('tab', { name: tabName })
              .getAttribute('aria-selected', { timeout: 1000 })
              .catch(() => null),
            buttons: states,
          },
          null,
          2,
        ),
      );
    }
    process.stdout.write(
      'FAIL ' +
        s +
        ' ' +
        String(e.message).split('\n').slice(0, 4).join('\n') +
        '\n',
    );
    await p.goto(base + '/setting', { waitUntil: 'domcontentloaded' });
  }
}
async function inventory() {
  const list = await p.getByRole('tab').allTextContents();
  assert.deepEqual(list, tabs);
  for (const s of tabs) {
    await step(s, async () => {
      await tab(s);
      await p.waitForTimeout(400);
      const snapshot = await pane().ariaSnapshot();
      assert(snapshot.length > 20);
      await fs.writeFile(
        path.join(out, name + '-' + tabs.indexOf(s) + '.yml'),
        snapshot.replace(
          /(Client ID[\s\S]{0,30})([0-9a-zA-Z_-]{14,40})/g,
          '$1[redacted]',
        ),
      );
      await assertVisibleGraphics(p);
      await p.screenshot({
        path: path.join(out, name + '-' + tabs.indexOf(s) + '.png'),
      });
      const g = await p.evaluate(() => ({
        vw: innerWidth,
        doc: document.documentElement.scrollWidth,
        visible: document
          .querySelector('[role=tabpanel]:not([hidden])')
          .getBoundingClientRect().width,
      }));
      assert(g.doc <= g.vw + 1, 'body overflow ' + JSON.stringify(g));
      hits.push({ tab: s, ...g });
    });
  }
}
try {
  const ac = await install();
  if (mobile) {
    device = await p.evaluate(() => ({
      width: window.innerWidth,
      touchPoints: navigator.maxTouchPoints,
      coarsePointer: matchMedia('(pointer: coarse)').matches,
    }));
    assert.equal(device.width, devices['Pixel 7'].viewport.width);
    assert(
      device.touchPoints > 0 && device.coarsePointer,
      'expected a touch viewport',
    );
  }
  if (name.includes('inventory')) await inventory();
  else {
    const { suite } = await import('./operations.mjs');
    await suite({
      name,
      activate,
      swipe,
      out,
      base,
      ac,
      p,
      ctx,
      account,
      fs,
      assert,
      tab,
      button,
      pane,
      field,
      txt,
      ack,
      rex,
      step,
      hits,
      login,
      createHmac,
    });
  }
} catch (e) {
  results.push({ s: 'bootstrap', ok: false, error: e.message });
  console.error(e.message);
} finally {
  await fs.writeFile(
    path.join(out, name + '-result.json'),
    JSON.stringify({ name, device, results, errors, hits }, null, 2),
  );
  await browser.close();
  if (errors.length || results.some((x) => !x.ok)) process.exitCode = 1;
}
