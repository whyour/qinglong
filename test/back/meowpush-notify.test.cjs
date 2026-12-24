const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const test = require('node:test');
const vm = require('node:vm');
const load = require('../helpers/load-security-module.cjs');

const key = 'mpdv' + '0'.repeat(16);
const url = 'https://send.meowpush.com/';
const accepted = { accepted: 2, failed: 0 };
const cases = [
  [200, accepted, true],
  [200, { accepted: 1, failed: 1, results: [{ key }] }, false],
  [200, { accepted: 0, failed: 0 }, false],
  [200, { accepted: 1 }, false],
  [200, { accepted: '1', failed: 0 }, false],
  [400, accepted, false],
  [0, null, false],
];

test('MeowPush keeps existing mode IDs and round trips in SystemNotify', () => {
  const protocol = load('back/protos/api.ts');
  const { NotificationModeStringMap } = load('back/config/const.ts', {
    './container': { maybeSudo: (x) => x },
  });
  assert.equal(protocol.NotificationMode.meowpush, 24);
  for (let value = 0; value <= 24; value++) {
    const name = protocol.notificationModeToJSON(value);
    assert.equal(protocol.notificationModeFromJSON(name), value);
    assert.equal(NotificationModeStringMap[value], name);
  }
  const rpc = protocol.SystemNotifyRequest;
  const request = rpc.create({
    title: 'title',
    content: 'body',
    notificationInfo: {
      type: 24,
      meowpushKey: key,
      meowpushGroup: 'Qinglong QA',
      meowpushLevel: 'time-sensitive',
      meowpushUrl: 'https://panel.example.com/',
    },
  });
  assert.equal(request.notificationInfo.meowpushLevel, 'time-sensitive');
  assert.equal(
    request.notificationInfo.meowpushUrl,
    'https://panel.example.com/',
  );
  assert.deepEqual(rpc.decode(rpc.encode(request).finish()), request);
  assert.deepEqual(rpc.fromJSON(rpc.toJSON(request)), request);
  // Fields 78 and 79 must keep their wire numbers even after regeneration.
  const binary = protocol.NotificationInfo.encode({
    type: 24,
    meowpushKey: 'k',
    meowpushGroup: 'g',
  }).finish();
  assert.deepEqual([...binary], [8, 24, 242, 4, 1, 107, 250, 4, 1, 103]);
  const old = protocol.NotificationInfo.decode(binary.slice(0, 6));
  assert.equal(old.meowpushKey, 'k');
  assert.equal(old.meowpushGroup, undefined);
  assert.equal(old.meowpushLevel, undefined);
  assert.equal(old.meowpushUrl, undefined);
});

const target = 'https://panel.example.com/';
const maxUrl = 'app:' + '🐈'.repeat(2044);
const configured = {
  group: 'Qinglong QA',
  level: 'time-sensitive',
  url: target,
};
// Null means reject before transport. Reuse these inputs in the panel and both script runtimes.
const optionalFields = [
  [{}, {}],
  [{ group: '', level: '', url: '' }, {}],
  [{ group: '  ', level: '  ', url: '  ' }, {}],
  [
    {
      group: ' Qinglong QA ',
      level: ' time-sensitive ',
      url: ' ' + target + ' ',
    },
    configured,
  ],
  [{ group: '  ' + '🐈'.repeat(64) + ' ' }, { group: '🐈'.repeat(64) }],
  [{ group: '🐈'.repeat(65) }, null],
  [{ level: 'active' }, { level: 'active' }],
  [
    { level: 'passive', url: 'myapp://task/1' },
    { level: 'passive', url: 'myapp://task/1' },
  ],
  [{ url: maxUrl }, { url: maxUrl }],
  [{ url: maxUrl + 'a' }, null],
  [{ url: '/relative' }, null],
  [{ url: 'https://' }, null],
  [{ url: '//example.org/path' }, null],
  [{ url: 'app://bad path' }, null],
  [{ level: 'critical' }, null],
  [{ level: 'timeSensitive' }, null],
];
test('MeowPush omits empty fields and validates notification groups, levels and absolute URIs', async () => {
  const calls = [];
  const Service = load('back/services/notify.ts', {
    typedi: { Service: () => (x) => x },
    '../shared/notificationAudit': { persistNotificationAudit: async () => {} },
    '../data/notificationSettings': {
      readNotificationMode: async () => ({
        type: 'meowpush',
        meowpushKey: key,
        meowpushGroup: ' Qinglong QA ',
        meowpushLevel: ' time-sensitive ',
        meowpushUrl: ' ' + target + ' ',
      }),
    },
    '../config/util': {},
    '../shared/i18n': { t: (x) => x },
    '../config/http': {
      httpClient: {
        request: async (target, options) => {
          calls.push({ target, ...options.json });
          return { statusCode: 200, body: { json: async () => accepted } };
        },
      },
    },
  }).default;
  const service = new Service();
  assert.equal(await service.notify('标题', '正文'), true);
  assert.deepEqual(calls.pop(), {
    target: url,
    key,
    title: '标题',
    body: '正文',
    ...configured,
  });
  for (const [{ group, level, url: link }, expected] of optionalFields) {
    const valid = expected !== null;
    assert.equal(
      await service.testNotify(
        {
          type: 'meowpush',
          meowpushKey: key,
          meowpushGroup: group,
          meowpushLevel: level,
          meowpushUrl: link,
        },
        '标题',
        '正文',
      ),
      valid,
    );
    assert.equal(calls.length, valid ? 1 : 0);
    if (valid)
      assert.deepEqual(calls.pop(), {
        target: url,
        key,
        title: '标题',
        body: '正文',
        ...expected,
      });
  }
});

test('panel tests and saved notifications check HTTP and all device outcomes', async () => {
  const calls = [],
    logs = [];
  let status = 200,
    result = accepted;
  const Service = load('back/services/notify.ts', {
    typedi: { Service: () => (x) => x },
    '../shared/notificationAudit': {
      persistNotificationAudit: async (entry) => logs.push(entry),
    },
    '../data/notificationSettings': {
      readNotificationMode: async () => ({
        type: 'meowpush',
        meowpushKey: key,
      }),
    },
    '../config/util': {},
    '../shared/i18n': { t: (x) => x },
    '../config/http': {
      httpClient: {
        request: async (url, options) => {
          calls.push({ url, ...options });
          if (!status) throw new Error('timeout: ' + key);
          return { statusCode: status, body: { json: async () => result } };
        },
      },
    },
  }).default;
  const service = new Service();
  const options = { type: 'meowpush', meowpushKey: key };
  assert.equal(
    await service.testNotify(
      { ...options, meowpushKey: 'invalid' },
      'test',
      'body',
    ),
    false,
  );
  assert.equal(calls.length, 0);
  assert.equal(await service.notify('青龙', '完成'), true);
  assert.equal(calls[0].method, 'POST');
  assert.equal(calls[0].url, url);
  assert.ok(calls[0].signal);
  assert.deepEqual(calls[0].json, { key, title: '青龙', body: '完成' });
  for (const [code, data, success] of cases) {
    status = code;
    result = data;
    assert.equal(
      await service.testNotify(options, '猫'.repeat(270), '📦'.repeat(4002)),
      success,
    );
    assert.equal(logs.at(-1).status, success ? 0 : 1);
    assert.equal(calls.at(-1).json.body, '📦'.repeat(4000));
    assert.equal(calls.at(-1).json.title, '猫'.repeat(256));
  }
  assert.equal(calls.length, cases.length + 1);
  assert.ok(!JSON.stringify(logs).includes(key));
});

test('JS helper only audits configured sends and keeps errors private', async () => {
  for (const [code, result, success, fields = {}, expected = {}] of [
    ...cases,
    [200, accepted, undefined],
    [200, accepted, false, { key: 'invalid' }, null],
    ...optionalFields.map(([input, expected]) => [
      200,
      accepted,
      expected !== null,
      input,
      expected,
    ]),
  ]) {
    const calls = [],
      logs = [],
      audit = [];
    const env = { HITOKOTO: 'false', QL_DIR: '/fixture' };
    if (success !== undefined) env.MEOWPUSH_KEY = key;
    for (const [name, value] of Object.entries(fields)) {
      env['MEOWPUSH_' + name.toUpperCase()] = value;
    }
    const context = {
      module: { exports: {} },
      process: { env, argv: [] },
      AbortSignal,
      URL,
      console: { log: (...args) => logs.push(args.map(String)) },
      require: (name) => {
        if (name === 'undici')
          return {
            request: async (url, opts) => {
              calls.push({ url, ...opts });
              if (!code) throw Error('timeout: ' + key);
              return { statusCode: code, body: { json: async () => result } };
            },
          };
        if (name.endsWith('notificationAudit.js'))
          return async (entry) => audit.push(entry);
        return require(name);
      },
    };
    vm.runInNewContext(fs.readFileSync('sample/notify.js', 'utf8'), context);
    await context.module.exports.sendNotify('标题', '正文');
    if (expected === null) {
      assert.equal(calls.length, 0);
      assert.equal(audit.length, 1);
      assert.equal(audit[0].success, false);
      continue;
    }
    assert.equal(calls.length, success === undefined ? 0 : 1);
    assert.equal(audit.length, calls.length);
    if (calls.length) {
      assert.equal(calls[0].url, url);
      assert.equal(calls[0].method, 'POST');
      assert.ok(calls[0].signal);
      assert.deepEqual(JSON.parse(calls[0].body), {
        key,
        title: '标题',
        body: '正文',
        ...expected,
      });
      assert.equal(audit[0].success, success);
      assert.equal(audit[0].notifyType, 'meowpush');
      assert.ok(!JSON.stringify([logs, audit]).includes(key));
    }
  }
});

test('Python helper uses a bounded non-redirecting request and records partial failures', () => {
  const script = `
import json, sys, types
sys.path.insert(0, "sample")
calls, logs = [], []
def post(url, **options):
    calls.append((url, options))
    if not status:
        raise TimeoutError(key)
    return types.SimpleNamespace(status_code=status, json=lambda: result)
sys.modules["requests"] = types.SimpleNamespace(post=post)
import notify
notify.report_notifications = lambda results, *_: logs.extend(results)
key = ${JSON.stringify(key)}
notify.send("标题", "正文", True, HITOKOTO=False)
assert not logs and not calls
status, result = 200, {"accepted":1, "failed":0}
notify.send("标题", "正文", True, HITOKOTO=False, MEOWPUSH_KEY="invalid")
assert logs.pop() == ("meowpush", False) and not calls
for fields, expected in json.loads(${JSON.stringify(
    JSON.stringify(optionalFields),
  )}):
    kwargs = {"MEOWPUSH_" + k.upper(): v for k,v in fields.items()}
    notify.send("标题", "正文", True, HITOKOTO=False, MEOWPUSH_KEY=key, **kwargs)
    assert logs.pop() == ("meowpush", expected is not None)
    if expected is None:
        assert not calls
    else:
        url, options = calls.pop()
        assert url == "https://send.meowpush.com/"
        assert options["json"] == {"key":key, "title":"标题","body":"正文", **expected}
for status, result, ok in [(200, {"accepted":2,"failed":0}, True),
                            (200, {"accepted":1,"failed":1,"key":key}, False),
                            (200, {"accepted":1,"failed":False}, False),
                            (400, {"accepted":1,"failed":0}, False),
                            (0, None, False)]:
    notify.send("标题", "正文", True, HITOKOTO=False, MEOWPUSH_KEY=key)
    assert logs.pop() == ("meowpush", ok)
    url, options = calls.pop()
    assert url == "https://send.meowpush.com/"
    assert options == {"json":{"key":key,"title":"标题","body":"正文"},
                       "timeout": notify.REQUEST_TIMEOUT, "allow_redirects": False}
    assert not calls and not logs
`;
  const python = process.platform === 'win32' ? 'python' : 'python3';
  const run = spawnSync(python, ['-'], {
    input: script,
    encoding: 'utf8',
    timeout: 15000,
  });
  assert.equal(run.status, 0, run.stderr);
  assert.ok(!(run.stdout + run.stderr).includes(key));
});
