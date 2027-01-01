const test = require('node:test'),
  assert = require('node:assert/strict'),
  fs = require('node:fs'),
  path = require('node:path'),
  vm = require('node:vm'),
  { spawnSync } = require('node:child_process');

const sample = (file) => path.join(__dirname, '../../sample', file);
const quoteHost = 'v1.hitokoto.cn';

async function sendFromJs(quote, config = {}) {
  const sent = [];
  let quoteRequests = 0;
  const context = {
    module: { exports: {} },
    console: { log() {}, info() {} },
    process: {
      env: { BARK_PUSH: 'https://bark.invalid/key', ...config },
      argv: ['node', 'job.js'],
    },
    // The real limit is 15 seconds; keep the hanging case short.
    AbortSignal: { timeout: () => AbortSignal.timeout(50) },
  };
  context.require = (name) => {
    if (name !== 'undici') return require(name);
    return {
      ProxyAgent: class {},
      FormData,
      request: async (url, options) => {
        if (new URL(url).host === quoteHost) {
          quoteRequests++;
          const text = await quote(options);
          return { body: { json: async () => JSON.parse(text) } };
        }
        sent.push(JSON.parse(options.body).body);
        return { body: { text: async () => '{"code":200}' } };
      },
    };
  };
  vm.runInNewContext(fs.readFileSync(sample('notify.js'), 'utf8'), context);
  await context.module.exports.sendNotify('title', 'content');
  return { sent, quoteRequests };
}

test('sample/notify.js still sends when the quote cannot be fetched', async () => {
  const failures = {
    'network error': async () => {
      throw new Error('connect ECONNREFUSED');
    },
    'HTML error page': async () => '<html>403 Forbidden</html>',
    'JSON without a quote': async () => '{"status":429}',
    // Without a time limit the late quote below would be sent.
    'no response': ({ signal }) =>
      new Promise((resolve, reject) => {
        const late = setTimeout(resolve, 2000, '{"hitokoto":"late"}');
        signal?.addEventListener('abort', () => {
          clearTimeout(late);
          reject(signal.reason);
        });
      }),
  };
  for (const [name, quote] of Object.entries(failures)) {
    const { sent, quoteRequests } = await sendFromJs(quote);
    assert.equal(quoteRequests, 1, name);
    assert.deepEqual(sent, ['content'], name);
  }
});

test('sample/notify.js appends the quote, and skips the request when disabled', async () => {
  const quote = async () => '{"hitokoto":"quote","from":"source"}';
  assert.deepEqual(await sendFromJs(quote), {
    sent: ['content\n\nquote    ----source'],
    quoteRequests: 1,
  });
  assert.deepEqual(await sendFromJs(quote, { HITOKOTO: 'false' }), {
    sent: ['content'],
    quoteRequests: 0,
  });
});

test('sample/notify.py still sends when the quote cannot be fetched', () => {
  const script = `
import os, sys, types

class Response:
    def __init__(self, body):
        self.body = body
    def json(self):
        if self.body is None:
            raise ValueError("not JSON")
        return self.body

def unreachable(url, **kwargs):
    raise OSError("connect timeout")

requests = types.ModuleType("requests")
sys.modules["requests"] = requests
sys.path.insert(0, ${JSON.stringify(path.dirname(sample('notify.py')))})
os.environ.pop("QL_DIR", None)
import notify

sent = []
def console(title, content):
    sent.append(content)
    return True
notify.console = console

for get, expected in [
    (unreachable, "content"),
    (lambda url, **kwargs: Response(None), "content"),
    (lambda url, **kwargs: Response({"status": 429}), "content"),
    (
        lambda url, **kwargs: Response({"hitokoto": "quote", "from": "source"}),
        "content\\n\\nquote    ----source",
    ),
]:
    sent.clear()
    requests.get = get
    notify.send("title", "content", True, HITOKOTO=True, CONSOLE=True)
    assert sent == [expected], sent

sent.clear()
requests.get = unreachable
notify.send("title", "content", True, HITOKOTO=False, CONSOLE=True)
assert sent == ["content"], sent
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
