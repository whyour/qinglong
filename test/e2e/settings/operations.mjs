import { load } from 'js-yaml';
import { checkAvatarCrop } from './avatar.mjs';
import path from 'node:path';
import os from 'node:os';
import zlib from 'node:zlib';
import { randomBytes } from 'node:crypto';
import { execFileSync } from 'node:child_process';
export async function suite(env) {
  const {
    p,
    activate,
    swipe,
    ctx,
    name,
    out,
    base,
    ac,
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
  } = env;
  const mobile = name.startsWith('mobile'),
    prefix = (mobile ? 'pixel' : 'desktop') + Date.now().toString().slice(-6);
  // Ant Design can retain a loading icon in the accessible name after the
  // button is interactive again. Identify the action by its displayed label.
  const readyButton = (label, scope) =>
    scope
      .locator('button:enabled:not(.ant-btn-loading):not([aria-busy="true"])')
      .filter({ hasText: rex(label) });
  const dialog = () => p.getByRole('dialog').last();
  const ok = (d) =>
    d.getByRole('button', { name: /确\s*(定|认)|^OK$/i }).last();
  const select = async (c, s) => {
    await activate(c);
    const visible = p
      .locator('[class*="select-item-option"]:not([class*="content"])')
      .filter({
        hasText: new RegExp(
          '^' + s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&') + '$',
        ),
      })
      .first();
    await activate(visible);
  };
  const dismissPicker = () => activate(p.getByRole('tab', { selected: true }));
  const selectedProvider = (label) =>
    pane().getByTitle(label, { exact: true }).filter({ visible: true });
  const dropdown = () => p.locator('.ant-select-dropdown:visible');
  const options = () => dropdown().locator('.ant-select-item-option-content');
  async function scrollProviders(direction) {
    const holder = dropdown().locator('[class$="-holder"]');
    const box = await holder.boundingBox();
    const x = box.x + box.width / 2;
    if (mobile) {
      const y = box.y + box.height * (direction > 0 ? 0.75 : 0.25);
      await swipe(x, y, 0, -direction * box.height * 0.16);
    } else {
      await holder.hover();
      await p.mouse.wheel(0, direction * box.height * 0.4);
    }
    await p.waitForTimeout(200);
  }
  async function findProvider(label, direction) {
    await options().first().waitFor();
    const option = options().filter({ hasText: rex(label) });
    const holder = dropdown().locator('[class$="-holder"]');
    // Opening a virtual dropdown may restore its previous scroll offset.
    // Search both ways and turn around at the real scroll boundaries.
    for (const dir of [direction, -direction]) {
      for (let i = 0; i < 32; i++) {
        if (await option.count()) return option;
        const atEdge = await holder.evaluate(
          (el, dir) =>
            dir < 0
              ? el.scrollTop <= 1
              : el.scrollTop + el.clientHeight >= el.scrollHeight - 1,
          dir,
        );
        if (atEdge) break;
        await scrollProviders(dir);
      }
    }
    throw Error('Notification option did not appear: ' + label);
  }
  async function chooseProvider(combo, label, direction) {
    await activate(combo);
    await activate(await findProvider(label, direction));
    await dropdown().waitFor({ state: 'hidden' });
    await selectedProvider(label).waitFor();
  }
  async function reloadTab(s) {
    await p.reload({ waitUntil: 'domcontentloaded' });
    await tab(s);
  }
  async function mustValue(loc, val) {
    await p
      .waitForFunction(
        ([el, v]) => {
          const n = document.querySelector(el);
          return n && n.value === v;
        },
        [
          await loc.evaluate((e) =>
            e.id
              ? '#' + CSS.escape(e.id)
              : '[placeholder="' + e.placeholder + '"]',
          ),
          val,
        ],
        { timeout: 4000 },
      )
      .catch(async () => assert.equal(await loc.inputValue(), val));
  }
  const set = (title, fn) => step(title, fn);
  if (name === 'race-probe' || name.endsWith('-ops')) {
    for (const [pageName, fieldName, changed] of [
      ['其他设置', '面板标题', 'unsavedLocalFixture'],
      ['依赖设置', '代理', 'http://127.0.0.1:17641/draft'],
    ]) {
      await set(
        'slow settings read / preserve pending ' + fieldName,
        async () => {
          await p.goto(base + '/setting', { waitUntil: 'domcontentloaded' });
          await tab('安全设置');
          let unblock, seen;
          const gate = new Promise((r) => (unblock = r)),
            found = new Promise((r) => (seen = r));
          const pattern = '**/api/system/config?*';
          await p.route(pattern, async (r) => {
            seen();
            await gate;
            await r.continue();
          });
          try {
            await tab(pageName, { waitForConfig: false });
            await found;
            const input = field(fieldName).getByRole('textbox');
            await input.fill(changed);
            const req = p.waitForResponse(
              (r) => new URL(r.url()).pathname === '/api/system/config',
            );
            unblock();
            await (await req).finished();
            await p.evaluate(
              () =>
                new Promise((r) =>
                  requestAnimationFrame(() => requestAnimationFrame(r)),
                ),
            );
            assert.equal(
              await input.inputValue(),
              changed,
              'pending GET overwrote an unsaved edit',
            );
          } finally {
            unblock();
            await p.unroute(pattern);
          }
        },
      );
    }
    if (name === 'race-probe') return;
  }
  const all = name.endsWith('ops'),
    chosen = (s) => all || name.endsWith('-' + s);
  if (chosen('security') && (!all || !process.env.SKIP_SECURITY)) {
    await set('security / change credentials and sign in again', async () => {
      await tab('安全设置');
      await p.getByPlaceholder('用户名', { exact: true }).fill(ac.user);
      const v = randomBytes(18).toString('hex') + 'Aa9';
      await p.getByPlaceholder('密码', { exact: true }).fill(v);
      await ack(() => activate(button('保存')), '/api/user');
      ac.pass = v;
      await fs.writeFile(account, JSON.stringify(ac), { mode: 0o600 });
      await p.waitForURL('**/login');
      await login(ac.user, v);
      await p.goto(base + '/setting', { waitUntil: 'domcontentloaded' });
      await tab('安全设置');
    });
    await set(
      'security / TOTP enrollment, required second factor login, disable and confirm',
      async () => {
        await tab('安全设置');
        const init = await ack(
          () => activate(button('启用')),
          '/api/user/two-factor/init',
          'GET',
        );
        await p.getByPlaceholder('123456').waitFor();
        const getCode = () => {
          const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567';
          let bits = '';
          for (const v of init.secret.replace(/=+$/, '').toUpperCase())
            bits += alphabet.indexOf(v).toString(2).padStart(5, '0');
          const key = Buffer.from(
            bits.match(/.{8}/g).map((x) => parseInt(x, 2)),
          );
          const m = Buffer.alloc(8);
          m.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 30000)));
          const h = createHmac('sha1', key).update(m).digest();
          return String(
            (h.readUInt32BE(h[19] & 15) & 0x7fffffff) % 1000000,
          ).padStart(6, '0');
        };
        await p.getByPlaceholder('123456').fill(getCode());
        assert.equal(
          await ack(
            () => activate(button('完成设置')),
            '/api/user/two-factor/active',
          ),
          true,
        );
        try {
          await p.evaluate(() => localStorage.removeItem('token'));
          await p.goto(base + '/login', { waitUntil: 'domcontentloaded' });
          await p.getByPlaceholder('用户名', { exact: true }).fill(ac.user);
          await p.getByPlaceholder('密码', { exact: true }).fill(ac.pass);
          await activate(p.locator('button[type=submit]'));
          await ack(
            () => p.getByPlaceholder('6位数字').fill(getCode()),
            '/api/user/two-factor/login',
          );
          await p.waitForFunction(() => Boolean(localStorage.getItem('token')));
          await p.goto(base + '/setting', { waitUntil: 'domcontentloaded' });
          await tab('安全设置');
        } finally {
          if (await button('禁用').count())
            await ack(
              () => activate(button('禁用')),
              '/api/user/two-factor/deactivate',
            );
        }
        await p.evaluate(() => localStorage.removeItem('token'));
        await login(ac.user, ac.pass);
        await p.goto(base + '/setting', { waitUntil: 'domcontentloaded' });
        await tab('安全设置');
        await button('启用').waitFor();
      },
    );
    await set(
      'security / cancel, zoom, rotate and persist the cropped avatar',
      async () => {
        await tab('安全设置');
        await checkAvatarCrop({
          page: p,
          pane,
          mobile,
          activate,
          reloadTab,
          ack,
        });
      },
    );
  }
  if (chosen('app')) {
    await set(
      'app / validate reserved name, create, edit, rotate secret, delete and reload',
      async () => {
        await tab('应用设置');
        await activate(button('创建应用'));
        await dialog().getByPlaceholder('请输入应用名称').fill('system');
        await activate(ok(dialog()));
        await txt(dialog(), '名称不能为保留关键字');
        await dialog().getByPlaceholder('请输入应用名称').fill(prefix);
        await select(dialog().getByRole('combobox'), '定时任务');
        await activate(dialog().getByPlaceholder('请输入应用名称'));
        const first = await ack(
          () => activate(ok(dialog())),
          '/api/apps',
          'POST',
        );
        await reloadTab('应用设置');
        let row = p.getByRole('row').filter({ hasText: prefix });
        await row.waitFor();
        await activate(row.getByRole('img', { name: 'edit' }));
        await dialog()
          .getByPlaceholder('请输入应用名称')
          .fill(prefix + '-edit');
        await ack(() => activate(ok(dialog())), '/api/apps');
        await reloadTab('应用设置');
        row = p.getByRole('row').filter({ hasText: prefix + '-edit' });
        await activate(row.getByRole('img', { name: 'reload' }));
        const rotated = await ack(
          () => activate(ok(dialog())),
          '/reset-secret',
        );
        assert(
          first.client_secret &&
            rotated.client_secret &&
            first.client_secret !== rotated.client_secret,
          'secret rotation',
        );
        await activate(row.getByRole('img', { name: 'delete' }));
        await ack(() => activate(ok(dialog())), '/api/apps', 'DELETE');
        await reloadTab('应用设置');
        await row.waitFor({ state: 'hidden' });
      },
    );
  }
  if (chosen('notification')) {
    await set(
      'notification / all provider-specific forms without external dispatch',
      async () => {
        await tab('通知设置');
        const c = pane().getByRole('combobox').first();
        await activate(c);
        const labels = new Set();
        // The selected provider may open the virtual list at its last item.
        await findProvider('Gotify', -1);
        for (let n = 0; n < 32; n++) {
          for (const label of await options().allTextContents())
            labels.add(label);
          if (labels.has('已关闭')) break;
          await scrollProviders(1);
        }
        assert.equal(labels.size, 27, 'notification provider count');
        assert(labels.has('喵Push'), 'MeowPush option is absent');
        await dismissPicker();
        for (const label of labels) {
          await chooseProvider(c, label, label === 'Gotify' ? -1 : 1);
          if (label === '已关闭')
            assert.equal(await pane().locator('label').count(), 1);
          else await pane().locator('label').nth(1).waitFor();
        }
        hits.push({ notificationProviders: [...labels] });
      },
    );
    await set(
      'notification / enumerate providers, validate, deliver to local webhook and re-read',
      async () => {
        await tab('通知设置');
        const c = pane().getByRole('combobox').first();
        await chooseProvider(c, '自定义通知', -1);
        const wh = 'http://127.0.0.1:17641/notify?title=$title';
        await activate(button('保存'));
        await p
          .locator('[aria-invalid=true], [class*=form-item-explain-error]')
          .first()
          .waitFor({ state: 'attached' });
        await select(p.getByRole('combobox', { name: /webhookMethod/ }), 'GET');
        await select(
          p.getByRole('combobox', { name: /webhookContentType/ }),
          'text/plain',
        );
        await p.getByRole('textbox', { name: /webhookUrl/ }).fill(wh);
        await ack(() => activate(button('保存')), '/api/user/notification');
        await reloadTab('通知设置');
        await mustValue(p.getByRole('textbox', { name: /webhookUrl/ }), wh);
      },
    );
    await set(
      'notification log / successful local webhook audit row',
      async () => {
        await tab('通知日志');
        const row = p
          .getByRole('row')
          .filter({ hasText: /webhook/i })
          .filter({ hasText: '成功' });
        await row.first().waitFor();
        assert((await row.first().innerText()).includes('系统通知'));
      },
    );
    await set('notification / turn off delivery and reload', async () => {
      await tab('通知设置');
      const c = pane().getByRole('combobox').first();
      await chooseProvider(c, '已关闭', 1);
      await ack(() => activate(button('保存')), '/api/user/notification');
      await reloadTab('通知设置');
      await selectedProvider('已关闭').waitFor();
    });
  }
  if (chosen('client'))
    await set(
      'client IP / invalid empty CIDR, trusted CIDR persistence and real diagnostic',
      async () => {
        await tab('客户端 IP');
        await activate(pane().getByText('指定地址或网段', { exact: true }));
        const t = pane().getByRole('textbox');
        await t.fill('');
        await activate(button('保存配置'));
        await txt(p, '请输入可信代理地址或网段');
        await t.fill('loopback,192.0.2.0/24');
        await ack(
          () => activate(button('保存配置')),
          '/api/system/client-ip/config',
        );
        await reloadTab('客户端 IP');
        await mustValue(t, 'loopback,192.0.2.0/24');
        await ack(
          () => activate(readyButton('重新诊断', pane())),
          '/api/system/client-ip/diagnose',
          'GET',
        );
        await txt(pane(), 'Socket 地址');
        await txt(pane(), '最终客户端 IP');
      },
    );
  if (chosen('dependence')) {
    for (const [label, value, ep, stream] of [
      ['代理', 'http://127.0.0.1:17641', 'dependence-proxy', false],
      ['Node 软件包镜像源', 'http://127.0.0.1:17641/npm', 'node-mirror', true],
      [
        'Python 软件包镜像源',
        'http://127.0.0.1:17641/simple/',
        'python-mirror',
        false,
      ],
    ]) {
      await set('dependency / persist ' + label, async () => {
        await tab('依赖设置');
        const f = field(label),
          input = f.getByRole('textbox');
        await input.fill(value);
        if (stream) {
          const resp = await Promise.all([
            p.waitForResponse(
              (x) =>
                x.url().includes('/' + ep) && x.request().method() === 'PUT',
            ),
            activate(button('确认', f)),
          ]);
          assert(resp[0].ok());
        } else
          await ack(
            () => activate(button('确认', f)),
            '/api/system/config/' + ep,
          );
        await reloadTab('依赖设置');
        await mustValue(input, value);
      });
    }
    await set(
      'dependency / Linux mirror backed by a local empty APT repository',
      async () => {
        await tab('依赖设置');
        const f = field('Linux 软件包镜像源');
        const i = f.getByRole('textbox'),
          value = 'http://127.0.0.1:17641/debian';
        await i.fill(value);
        const [r] = await Promise.all([
          p.waitForResponse(
            (r) =>
              r.url().includes('/linux-mirror') &&
              r.request().method() === 'PUT',
          ),
          activate(button('确认', f)),
        ]);
        assert(r.ok());
        await pane()
          .getByText(/update linux mirror end/)
          .waitFor({ timeout: 65000 });
        await reloadTab('依赖设置');
        await mustValue(i, value);
      },
    );
    await set(
      'dependency / clear isolated Node and Python caches',
      async () => {
        await reloadTab('依赖设置');
        const f = field('清除依赖缓存');
        for (const type of ['node', 'python3']) {
          if (type === 'python3') await select(f.getByRole('combobox'), type);
          await ack(
            () => activate(readyButton('确认', f)),
            '/api/system/config/dependence-clean',
            'PUT',
            { type },
          );
        }
      },
    );
  }
  if (chosen('other')) {
    for (const [l, v, ep, type] of [
      ['面板标题', '本地设置验收', 'panel-title', 'textbox'],
      ['日志删除频率', '4', 'log-remove-frequency', 'spinbutton'],
      ['定时任务并发数', '2', 'cron-concurrency', 'spinbutton'],
    ])
      await set('other / persist ' + l, async () => {
        await tab('其他设置');
        const f = field(l),
          i = f.getByRole(type);
        await i.fill(v);
        await ack(
          () => activate(button('确认', f)),
          '/api/system/config/' + ep,
        );
        await reloadTab('其他设置');
        await mustValue(i, v);
      });
    await set(
      'other / retention policy, preview and isolated cleanup',
      async () => {
        await tab('其他设置');
        const f = field('历史数据保留与手动清理'),
          i = f.getByRole('spinbutton');
        await i.nth(0).fill('30');
        await i.nth(1).fill('15');
        await ack(
          () => activate(button('保存设置')),
          '/api/system/storage-retention/config',
        );
        await reloadTab('其他设置');
        await p.waitForFunction(() =>
          [...document.querySelectorAll('input')].some((x) => x.value === '30'),
        );
        assert.equal(await i.nth(1).inputValue(), '15');
        await ack(
          () => activate(button('预览清理')),
          '/api/system/storage-retention/preview',
          'POST',
        );
        await txt(dialog(), '将删除触发记录');
        await ack(
          () => activate(button('确认清理', dialog())),
          '/api/system/storage-retention/cleanup',
          'POST',
        );
      },
    );
    await set('other / timezone persisted', async () => {
      await tab('其他设置');
      const f = field('时区'),
        c = f.getByRole('combobox');
      await activate(c);
      await c.fill('UTC');
      await activate(p.getByText('UTC', { exact: true }).last());
      await ack(
        () => activate(button('确认', f)),
        '/api/system/config/timezone',
      );
      await reloadTab('其他设置');
      await txt(f, 'UTC');
    });
    await set('other / generated SSH key, reload match and clear', async () => {
      await tab('其他设置');
      const f = field('全局SSH私钥'),
        i = f.getByRole('textbox');
      const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-test-key-'));
      try {
        const file = path.join(dir, 'fixture');
        execFileSync('ssh-keygen', [
          '-q',
          '-t',
          'ed25519',
          '-N',
          '',
          '-f',
          file,
        ]);
        const key = (await fs.readFile(file, 'utf8')).trim();
        await i.fill(key);
        await ack(
          () => activate(button('确认', f)),
          '/api/system/config/global-ssh-key',
        );
        await reloadTab('其他设置');
        assert((await i.inputValue()).trim() === key, 'generated key mismatch');
        await i.fill('');
        await ack(
          () => activate(button('确认', f)),
          '/api/system/config/global-ssh-key',
        );
        await reloadTab('其他设置');
        assert((await i.inputValue()) === '', 'expected empty SSH field');
      } finally {
        await fs.rm(dir, { recursive: true, force: true });
      }
    });
    await set('other / persist browser theme', async () => {
      await tab('其他设置');
      await activate(pane().getByText('暗色', { exact: true }));
      await reloadTab('其他设置');
      assert.equal(
        await pane().getByRole('radio', { name: '暗色' }).isChecked(),
        true,
      );
      await activate(pane().getByText('亮色', { exact: true }));
      await reloadTab('其他设置');
      assert.equal(
        await pane().getByRole('radio', { name: '亮色' }).isChecked(),
        true,
      );
    });
    await set(
      'other / backup download and restore upload to isolated confirmation',
      async () => {
        await tab('其他设置');
        await activate(button('备份'));
        const files = dialog().getByRole('checkbox', { name: '配置文件' });
        if (!(await files.isChecked())) await activate(files);
        assert(await files.isChecked());
        const [d] = await Promise.all([
          p.waitForEvent('download'),
          activate(button('开始备份', dialog())),
        ]);
        const buf = await fs.readFile(await d.path());
        assert.equal(d.suggestedFilename(), 'data.tgz');
        assert(zlib.gunzipSync(buf).length > 512);
        await Promise.all([
          p.waitForResponse(
            (x) => x.url().includes('/system/data/import') && x.ok(),
          ),
          pane().locator('input[type=file]').setInputFiles({
            name: 'data.tgz',
            mimeType: 'application/gzip',
            buffer: buf,
          }),
        ]);
        await txt(dialog(), '备份数据上传成功');
        await activate(button('取消', dialog()));
      },
    );
    await set('other / local update manifest dialog and cancel', async () => {
      await tab('其他设置');
      const { changeLog } = load(
        await fs.readFile(
          new URL('../../../version.yaml', import.meta.url),
          'utf8',
        ),
      );
      assert.ok(changeLog.trim());
      let called = 0;
      const pattern = '**/api/system/update-check*';
      const respond = (route) => {
        called++;
        return route.fulfill({
          json: {
            code: 200,
            data: {
              hasNewVersion: true,
              lastVersion: '2.99.0',
              lastLog: changeLog,
            },
          },
        });
      };
      await ctx.route(pattern, respond);
      try {
        await activate(button('检查更新'));
        await txt(dialog(), '2.99.0');
        const notes = dialog().locator('pre');
        assert.equal((await notes.innerText()).trim(), changeLog.trim());
        assert.ok(
          await notes.evaluate((el) => el.scrollWidth <= el.clientWidth + 1),
          'The release notes should wrap within the dialog',
        );
        await activate(button('以后再说', dialog()));
        await notes.waitFor({ state: 'hidden' });
        assert.equal(called, 1);
      } finally {
        await ctx.unroute(pattern, respond);
      }
    });
    await set(
      'other / English and Chinese language switch across reload',
      async () => {
        await tab('其他设置');
        const c = field('语言').getByRole('combobox');
        await select(c, 'English');
        await p.getByRole('tab', { name: /Security/i }).waitFor();
        await tab('Other Settings');
        await select(field(/Language/i).getByRole('combobox'), '简体中文');
        await p.getByRole('tab', { name: '安全设置' }).waitFor();
      },
    );
  }
  if (chosen('logs')) {
    await set(
      'login log / timestamp, client and login success row',
      async () => {
        await tab('登录日志');
        await p
          .getByRole('row')
          .filter({ hasText: /desktop|mobile/i })
          .filter({ hasText: '成功' })
          .first()
          .waitFor();
      },
    );
    await set(
      'login log / add and remove isolated test-net address from blacklist',
      async () => {
        await tab('登录日志');
        let row = pane()
          .getByRole('row')
          .filter({ hasText: '192.0.2.24' })
          .first();
        await activate(row.getByRole('button', { name: '加入黑名单' }));
        const yes = p.getByRole('button', { name: /^确\s*(定|认)$/ }).last();
        await ack(() => activate(yes), '/api/user/ip-blacklist');
        await reloadTab('登录日志');
        await activate(row.getByRole('button', { name: '移出黑名单' }));
        await ack(() => activate(yes), '/api/user/ip-blacklist', 'DELETE');
        await reloadTab('登录日志');
        await row.getByRole('button', { name: '加入黑名单' }).waitFor();
      },
    );
    await set(
      'system log / date picker, editor navigation and clear panel logs',
      async () => {
        await tab('系统日志');
        await activate(button('vertical-align-top'));
        await activate(button('vertical-align-bottom'));
        await activate(p.getByRole('textbox', { name: '开始日期' }));
        await p.locator('[class*="picker-panel"]').first().waitFor();
        await dismissPicker();
        await ack(
          () => activate(button('清空日志')),
          '/api/system/log',
          'DELETE',
        );
      },
    );
  }
  if (name === 'mobile-actions') {
    await set('mobile / edit app modal and cancel using touch', async () => {
      await tab('应用设置');
      await button('创建应用').tap();
      await dialog().getByPlaceholder('请输入应用名称').fill('mobile-local');
      await button('取消', dialog()).tap();
      await dialog().waitFor({ state: 'hidden' });
    });
    await set('mobile / notification picker and select closed', async () => {
      await tab('通知设置');
      const c = pane().getByRole('combobox').first();
      await chooseProvider(c, '已关闭', 1);
      await ack(() => button('保存').tap(), '/api/user/notification');
      await reloadTab('通知设置');
      await selectedProvider('已关闭').waitFor();
    });
    await set('mobile / date picker open and dismiss', async () => {
      await tab('系统日志');
      await pane().getByRole('textbox', { name: '开始日期' }).tap();
      await p.locator('[class*="picker-panel"]').first().waitFor();
      await dismissPicker();
    });
    await set('mobile / IP diagnose and modes', async () => {
      await tab('客户端 IP');
      await pane().getByText('固定多层', { exact: true }).tap();
      await pane().getByRole('spinbutton').waitFor();
      await pane()
        .getByRole('cell', { name: 'Socket 地址', exact: true })
        .waitFor();
      await ack(
        () => readyButton('重新诊断', pane()).tap(),
        '/api/system/client-ip/diagnose',
        'GET',
      );
      await txt(pane(), 'Socket 地址');
    });
    await set(
      'mobile / dependency and retention forms, preview and cancel',
      async () => {
        await tab('依赖设置');
        await field('代理').getByRole('textbox').tap();
        await tab('其他设置');
        await ack(
          () => button('预览清理').tap(),
          '/api/system/storage-retention/preview',
          'POST',
        );
        await button('取消', dialog()).tap();
      },
    );
    await set(
      'mobile / real login log, notification log and about links',
      async () => {
        await tab('登录日志');
        await p
          .getByRole('row')
          .filter({ hasText: 'mobile' })
          .first()
          .waitFor();
        await tab('通知日志');
        await pane().getByRole('columnheader', { name: '推送渠道' }).waitFor();
        await tab('关于');
        assert.equal(await pane().getByRole('link').count(), 4);
      },
    );
  }
  if (chosen('about'))
    await set(
      'about / version, release date and all four external target URLs',
      async () => {
        await tab('关于');
        const { version } = JSON.parse(
          await fs.readFile(
            new URL('../../../package.json', import.meta.url),
            'utf8',
          ),
        );
        await txt(pane(), `v${version}`);
        const logo = await pane()
          .getByRole('img', { name: '青龙' })
          .evaluate(async (img) => {
            await img.decode();
            const { width, height } = img.getBoundingClientRect();
            return {
              width,
              height,
              ratio: img.naturalWidth / img.naturalHeight,
            };
          });
        assert(
          logo.width > 0 &&
            Math.abs(logo.width / logo.height - logo.ratio) < 0.01,
          'about logo aspect ratio',
        );
        const a = await pane()
          .getByRole('link')
          .evaluateAll((es) =>
            es.map((e) => ({ u: e.href, target: e.target })),
          );
        assert.equal(a.length, 4);
        assert(
          a.every((e) => e.u.startsWith('https://') && e.target === '_blank'),
        );
        assert(a.some((e) => e.u.includes('/issues')));
      },
    );
}
