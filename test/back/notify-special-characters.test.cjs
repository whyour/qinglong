const test = require('node:test'),
  assert = require('node:assert/strict'),
  fs = require('node:fs'),
  path = require('node:path'),
  vm = require('node:vm'),
  { spawnSync } = require('node:child_process');

const sample = (file) => path.join(__dirname, '../../sample', file);
const title = 'A & B "1" + 1';
const content = 'https://a.invalid/?x=1&y=2#z\n50%25 \\ 100% 青龙';

async function sendFromJs(config) {
  const sent = [];
  const context = {
    module: { exports: {} },
    console: { log() {}, info() {} },
    process: {
      env: { HITOKOTO: 'false', ...config },
      argv: ['node', 'job.js'],
    },
  };
  context.require = (name) => {
    if (name !== 'undici') return require(name);
    return {
      ProxyAgent: class {},
      FormData,
      request: async (url, options) => {
        sent.push(Object.fromEntries(new URLSearchParams(options.body)));
        return { body: { text: async () => '{}' } };
      },
    };
  };
  vm.runInNewContext(fs.readFileSync(sample('notify.js'), 'utf8'), context);
  await context.module.exports.sendNotify(title, content);
  assert.equal(sent.length, 1);
  return sent[0];
}

test('sample/notify.js delivers the whole message in form bodies', async () => {
  const chat = await sendFromJs({
    CHAT_URL: 'https://chat.invalid/',
    CHAT_TOKEN: 'token',
  });
  assert.deepEqual(JSON.parse(chat.payload), { text: `${title}\n${content}` });

  assert.deepEqual(await sendFromJs({ DEER_KEY: 'key' }), {
    pushkey: 'key',
    text: title,
    desp: content,
    type: 'markdown',
  });

  assert.deepEqual(await sendFromJs({ IGOT_PUSH_KEY: 'a'.repeat(24) }), {
    title,
    content,
  });

  assert.deepEqual(await sendFromJs({ QMSG_KEY: 'key', QMSG_TYPE: 'send' }), {
    msg: `${title}\n\n${content}`,
  });
});

test('sample/notify.py delivers the whole message to go-cqhttp and Chat', () => {
  const script = `
import json, os, sys, types, urllib.parse

class Response:
    status_code = 200
    def json(self):
        return {"status": "ok"}

sent = []
def get(url, **kwargs):
    sent.append(urllib.parse.parse_qs(urllib.parse.urlsplit(url).query))
    return Response()
def post(url, data, **kwargs):
    sent.append(urllib.parse.parse_qs(data) if isinstance(data, str) else data)
    return Response()

requests = types.ModuleType("requests")
requests.get = get
requests.post = post
sys.modules["requests"] = requests
sys.path.insert(0, ${JSON.stringify(path.dirname(sample('notify.py')))})
os.environ.pop("QL_DIR", None)
import notify

title = ${JSON.stringify(title)}
content = ${JSON.stringify(content)}
notify.push_config = {
    "GOBOT_URL": "http://127.0.0.1/send_private_msg",
    "GOBOT_QQ": "user_id=1",
    "GOBOT_TOKEN": "token",
    "CHAT_URL": "https://chat.invalid/",
    "CHAT_TOKEN": "token",
}
assert notify.go_cqhttp(title, content)
assert sent.pop() == {
    "access_token": ["token"],
    "user_id": ["1"],
    "message": [f"标题:{title}\\n内容:{content}"],
}
assert notify.chat(title, content)
assert json.loads(sent.pop()["payload"]) == {"text": f"{title}\\n{content}"}
print("PYTHON_OK")
`;
  const python = process.platform === 'win32' ? 'python' : 'python3';
  const result = spawnSync(python, ['-B', '-'], {
    input: script,
    encoding: 'utf8',
    timeout: 15000,
    env: { ...process.env, QL_DIR: '', PYTHONIOENCODING: 'utf-8' },
  });
  assert.equal(result.status, 0, result.stdout + result.stderr);
  assert.match(result.stdout, /PYTHON_OK/);
});
