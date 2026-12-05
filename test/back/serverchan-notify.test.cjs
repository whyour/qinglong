const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');
const load = require('../helpers/load-security-module.cjs');

const back = (file) => path.join(__dirname, '../../back', file);
const sample = (file) => path.join(__dirname, '../../sample', file);

const MAX_KEY = 'scx-12345-AbCdEfGhIjKlMnOpQrStUvWx';
const SC3_KEY = 'sctp12345tAbCdEf';
const TURBO_KEY = 'SCT12345TAbCdEf';
const INVALID_SCX_KEYS = [
  'scx-0-abc',
  'scx-abc-def',
  'scx-1-',
  'scx-1',
  'scx-123456789012345678901-abc',
  'scx-1-abc\ndef',
];
const INVALID_SCTP_KEYS = ['sctpabc', 'sctp12345'];

function loadNotificationService(httpPost) {
  const decorators = { Service: () => (x) => x, Inject: () => () => {} };
  return load(back('services/notify.ts'), {
    typedi: decorators,
    '../shared/notificationAudit': {
      persistNotificationAudit: async () => {},
    },
    '../data/notificationSettings': {
      readNotificationMode: async () => ({ type: '' }),
    },
    '../config/util': {},
    '../shared/i18n': { t: (x) => x },
    '../config/http': {
      httpClient: {
        post: httpPost,
      },
    },
  });
}

function loadSampleNotifyJs(
  config = {},
  response = { code: 0, message: '', data: {} },
) {
  const calls = [];
  const auditLogs = [];
  const consoleLogs = [];
  const source = fs.readFileSync(sample('notify.js'), 'utf8');

  const transport = async (url, options) => {
    calls.push({ url, options });
    return {
      statusCode: 200,
      body: { text: async () => JSON.stringify(response) },
    };
  };

  const context = {
    module: { exports: {} },
    console: {
      log: (...args) => consoleLogs.push(args.map(String).join(' ')),
      info: (...args) => consoleLogs.push(args.map(String).join(' ')),
    },
    process: {
      env: { QL_DIR: '/fixture', HITOKOTO: 'false', ...config },
      argv: ['node', '/fixture/scripts/test-job.js'],
    },
    Buffer,
    URL,
    setTimeout,
    clearTimeout,
  };

  context.require = (name) => {
    if (name === 'undici') {
      return { request: transport, ProxyAgent: class {}, FormData };
    }
    if (name === '/fixture/shell/preload/notificationAudit.js') {
      return async (entry) => {
        auditLogs.push(entry);
      };
    }
    return require(name);
  };

  vm.runInNewContext(source, context, {
    filename: sample('notify.js'),
  });

  return {
    sendNotify: context.module.exports.sendNotify,
    calls,
    auditLogs,
    consoleLogs,
  };
}

test('back/services/notify.ts routes Max, SC3, and Turbo SendKeys with exact case preservation', async () => {
  const calls = [];
  const mod = loadNotificationService(async (url, options) => {
    calls.push({ url, options });
    return { code: 0, message: '', data: { pushid: '1' } };
  });

  assert.equal(typeof mod.resolveServerChanUrl, 'function');
  assert.equal(
    mod.resolveServerChanUrl(MAX_KEY),
    `https://12345.max.ft07.com/${MAX_KEY}.send`,
  );
  assert.equal(
    mod.resolveServerChanUrl(`  ${MAX_KEY}  `),
    `https://12345.max.ft07.com/${MAX_KEY}.send`,
  );
  assert.equal(
    mod.resolveServerChanUrl(SC3_KEY),
    `https://12345.push.ft07.com/send/${SC3_KEY}.send`,
  );
  assert.equal(
    mod.resolveServerChanUrl(TURBO_KEY),
    `https://sctapi.ftqq.com/${TURBO_KEY}.send`,
  );

  const service = new mod.default();

  for (const [key, expectedUrl] of [
    [`  ${MAX_KEY}\n`, `https://12345.max.ft07.com/${MAX_KEY}.send`],
    [SC3_KEY, `https://12345.push.ft07.com/send/${SC3_KEY}.send`],
    [TURBO_KEY, `https://sctapi.ftqq.com/${TURBO_KEY}.send`],
  ]) {
    const ok = await service.testNotify(
      { type: 'serverChan', serverChanKey: key },
      'Test Title',
      'Line 1\nLine 2',
    );
    assert.equal(ok, true);
    const call = calls.at(-1);
    assert.equal(call.url, expectedUrl);
    assert.equal(
      call.options.headers['Content-Type'],
      'application/x-www-form-urlencoded',
    );
    assert.equal(
      call.options.body,
      'title=Test%20Title&desp=Line%201%0ALine%202',
    );
  }

  // Verify notify() also routes Max SendKey and handles legacy errno/data.errno responses
  const notifyOk = await service.notify('Notify Title', 'Notify Body', {
    type: 'serverChan',
    serverChanKey: MAX_KEY,
  });
  assert.equal(notifyOk, true);
  assert.equal(calls.at(-1).url, `https://12345.max.ft07.com/${MAX_KEY}.send`);

  for (const legacyResp of [{ errno: 0 }, { data: { errno: 0 } }]) {
    const legacyMod = loadNotificationService(async () => legacyResp);
    const legacyService = new legacyMod.default();
    assert.equal(
      await legacyService.testNotify(
        { type: 'serverChan', serverChanKey: TURBO_KEY },
        'Legacy',
        'Body',
      ),
      true,
    );
  }
});

test('back/services/notify.ts rejects invalid scx-/sctp keys without fallback or secret leak', async () => {
  const calls = [];
  const mod = loadNotificationService(async (url, options) => {
    calls.push({ url, options });
    return { code: 0, message: '', data: {} };
  });
  const service = new mod.default();

  for (const badKey of [...INVALID_SCX_KEYS, ...INVALID_SCTP_KEYS]) {
    assert.throws(
      () => mod.resolveServerChanUrl(badKey),
      (err) => {
        assert.ok(err instanceof Error);
        assert.ok(
          !err.message.includes(badKey),
          `leaked key in: ${err.message}`,
        );
        assert.ok(!err.message.includes('ft07.com'));
        assert.ok(!err.message.includes('ftqq.com'));
        return true;
      },
    );

    await assert.rejects(
      () =>
        service.testNotify(
          { type: 'serverChan', serverChanKey: badKey },
          'Title',
          'Body',
        ),
      (err) => {
        assert.ok(err instanceof Error);
        assert.ok(
          !err.message.includes(badKey),
          `leaked key in: ${err.message}`,
        );
        return true;
      },
    );

    const origConsoleError = console.error;
    const errors = [];
    console.error = (...args) => errors.push(args.map(String).join(' '));
    try {
      const ok = await service.notify('Title', 'Body', {
        type: 'serverChan',
        serverChanKey: badKey,
      });
      assert.equal(ok, false);
    } finally {
      console.error = origConsoleError;
    }
    assert.ok(!errors.join('\n').includes(badKey));
  }

  assert.equal(calls.length, 0);
});

test('sample/notify.js routes Max, SC3, and Turbo PUSH_KEYs accurately', async () => {
  for (const [key, expectedUrl] of [
    [` ${MAX_KEY} `, `https://12345.max.ft07.com/${MAX_KEY}.send`],
    [SC3_KEY, `https://12345.push.ft07.com/send/${SC3_KEY}.send`],
    [TURBO_KEY, `https://sctapi.ftqq.com/${TURBO_KEY}.send`],
  ]) {
    const runner = loadSampleNotifyJs({ PUSH_KEY: key });
    await runner.sendNotify('Hello Title', 'Line1\nLine2');

    assert.equal(runner.calls.length, 1);
    assert.equal(runner.calls[0].url, expectedUrl);
    assert.equal(runner.calls[0].options.method, 'POST');
    assert.equal(
      runner.calls[0].options.headers['Content-Type'],
      'application/x-www-form-urlencoded',
    );
    assert.equal(
      runner.calls[0].options.body,
      'text=Hello%20Title&desp=Line1%0A%0ALine2',
    );
    assert.equal(runner.auditLogs.length, 1);
    assert.equal(runner.auditLogs[0].notifyType, 'server');
    assert.equal(runner.auditLogs[0].success, true);
  }
});

test('sample/notify.js rejects invalid scx-/sctp PUSH_KEYs without HTTP fallback or key leak', async () => {
  for (const badKey of [...INVALID_SCX_KEYS, ...INVALID_SCTP_KEYS]) {
    const runner = loadSampleNotifyJs({ PUSH_KEY: badKey });
    await runner.sendNotify('Hello Title', 'Body');

    assert.equal(
      runner.calls.length,
      0,
      `expected no HTTP call for invalid key ${badKey}, got ${JSON.stringify(
        runner.calls,
      )}`,
    );
    assert.equal(runner.auditLogs.length, 1);
    assert.equal(runner.auditLogs[0].notifyType, 'server');
    assert.equal(runner.auditLogs[0].success, false);

    const combinedLogs = runner.consoleLogs.join('\n');
    assert.ok(combinedLogs.length > 0, 'expected explicit error log');
    assert.ok(
      !combinedLogs.includes(badKey),
      `leaked key in console log: ${combinedLogs}`,
    );
    assert.ok(!combinedLogs.includes('ft07.com'));
    assert.ok(!combinedLogs.includes('ftqq.com'));
  }
});

test('sample/notify.py routes Max, SC3, and Turbo PUSH_KEYs and rejects invalid keys safely', () => {
  const pyScript = `
import io
import os
import sys
import types
from contextlib import redirect_stdout

calls = []

class FakeResp:
    def json(self):
        return {"code": 0, "message": "", "data": {"pushid": "1"}}

requests_mod = types.ModuleType("requests")
def fake_post(url, data=None, timeout=None, **kwargs):
    calls.append({"url": url, "data": data, "timeout": timeout})
    return FakeResp()
requests_mod.post = fake_post
requests_mod.get = lambda *a, **k: FakeResp()
requests_mod.request = lambda *a, **k: FakeResp()
sys.modules["requests"] = requests_mod

os.environ.pop("QL_DIR", None)
sys.path.insert(0, ${JSON.stringify(path.dirname(sample('notify.py')))})
import notify

max_key = ${JSON.stringify(MAX_KEY)}
sc3_key = ${JSON.stringify(SC3_KEY)}
turbo_key = ${JSON.stringify(TURBO_KEY)}
invalid_keys = ${JSON.stringify([...INVALID_SCX_KEYS, ...INVALID_SCTP_KEYS])}

assert hasattr(notify, "resolve_serverchan_url"), "resolve_serverchan_url missing"
assert notify.resolve_serverchan_url(max_key) == f"https://12345.max.ft07.com/{max_key}.send"
assert notify.resolve_serverchan_url(f"  {max_key}\\n") == f"https://12345.max.ft07.com/{max_key}.send"
assert notify.resolve_serverchan_url(sc3_key) == f"https://12345.push.ft07.com/send/{sc3_key}.send"
assert notify.resolve_serverchan_url(turbo_key) == f"https://sctapi.ftqq.com/{turbo_key}.send"

for key, expected in [
    (f"  {max_key}  ", f"https://12345.max.ft07.com/{max_key}.send"),
    (sc3_key, f"https://12345.push.ft07.com/send/{sc3_key}.send"),
    (turbo_key, f"https://sctapi.ftqq.com/{turbo_key}.send"),
]:
    calls.clear()
    notify.push_config["PUSH_KEY"] = key
    res = notify.serverJ("Py Title", "L1\\nL2")
    assert res is True, f"expected True, got {res}"
    assert len(calls) == 1
    assert calls[0]["url"] == expected, f"got {calls[0]['url']}, expected {expected}"
    assert calls[0]["data"] == {"text": "Py Title", "desp": "L1\\n\\nL2"}
    assert calls[0]["timeout"] == notify.REQUEST_TIMEOUT

for bad_key in invalid_keys:
    calls.clear()
    try:
        notify.resolve_serverchan_url(bad_key)
        raise AssertionError(f"expected ValueError for {bad_key}")
    except ValueError as e:
        msg = str(e)
        assert bad_key not in msg, f"leaked key in ValueError: {msg}"
        assert "ft07.com" not in msg and "ftqq.com" not in msg

    notify.push_config["PUSH_KEY"] = bad_key
    buf = io.StringIO()
    with redirect_stdout(buf):
        try:
            notify.serverJ("Py Title", "Body")
            raise AssertionError(f"expected serverJ ValueError for {bad_key}")
        except ValueError as e:
            assert bad_key not in str(e)
    out = buf.getvalue()
    assert bad_key not in out, f"leaked key in stdout: {out}"
    assert "ft07.com" not in out and "ftqq.com" not in out
    assert len(calls) == 0, f"expected 0 calls for {bad_key}, got {calls}"

# Verify notify.send() handles invalid scx- key safely without HTTP calls or leaking key
calls.clear()
buf = io.StringIO()
with redirect_stdout(buf):
    notify.send(
        "Send Title",
        "Send Body",
        ignore_default_config=True,
        HITOKOTO=False,
        PUSH_KEY="scx-0-abc",
    )
send_out = buf.getvalue()
assert "scx-0-abc" not in send_out, f"leaked key in send stdout: {send_out}"
assert len(calls) == 0, f"expected 0 calls from notify.send, got {calls}"

print("PYTHON_OK")
`;

  const python = process.platform === 'win32' ? 'python' : 'python3';
  const result = spawnSync(python, ['-'], {
    input: pyScript,
    encoding: 'utf8',
    timeout: 15000,
    env: { ...process.env, QL_DIR: '' },
  });
  assert.equal(result.status, 0, result.stdout + result.stderr);
  assert.match(result.stdout, /PYTHON_OK/);
});
