const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const path = require('node:path');
const os = require('node:os');
const test = require('node:test');
const load = require('../helpers/load-security-module.cjs');

async function fixture(t) {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-comparison-'));
  t.after(() => fs.rm(root, { recursive: true, force: true }));
  const configPath = path.join(root, 'config');
  const samplePath = path.join(root, 'sample');
  await Promise.all([fs.mkdir(configPath), fs.mkdir(samplePath)]);
  const filename = path.join(samplePath, 'config.sample.sh');
  await fs.writeFile(filename, '# packaged');
  let upstream;
  const { default: ConfigService } = load(
    path.join(__dirname, '../../back/services/config.ts'),
    {
      '../config': { configPath, samplePath, blackFileList: [] },
      '../config/util': {
        getFileContentByName: (file) => fs.readFile(file, 'utf8'),
      },
      '../shared/i18n': { t: (value) => value },
      typedi: { Service: () => (service) => service },
      undici: {
        request: async () => {
          if (upstream instanceof Error) throw upstream;
          return upstream;
        },
      },
    },
  );
  return {
    filename,
    upstream(value) {
      upstream = value;
    },
    async read(file = 'sample/config.sample.sh') {
      const response = {
        statusCode: 200,
        status(code) {
          this.statusCode = code;
          return this;
        },
        send(payload) {
          this.payload = payload;
          return this;
        },
      };
      await new ConfigService().getFile(file, response);
      return [response.statusCode, response.payload];
    },
  };
}

test('comparison samples use upstream successes, including empty files', async (t) => {
  const f = await fixture(t);
  for (const content of ['# latest upstream', '']) {
    f.upstream({ statusCode: 200, body: { text: async () => content } });
    assert.deepEqual(await f.read(), [200, { code: 200, data: content }]);
  }
});
test('comparison samples use the packaged file for offline and HTTP errors', async (t) => {
  const f = await fixture(t);
  f.upstream(new Error('offline'));
  assert.deepEqual(await f.read(), [200, { code: 200, data: '# packaged' }]);
  let discarded = false;
  f.upstream({
    statusCode: 404,
    body: {
      dump: async () => {
        discarded = true;
      },
      text: async () => 'upstream error HTML',
    },
  });
  assert.deepEqual(await f.read(), [200, { code: 200, data: '# packaged' }]);
  assert.equal(discarded, true);
});
test('unlisted or missing packaged samples report a missing file', async (t) => {
  const f = await fixture(t);
  f.upstream(new Error('offline'));
  await fs.writeFile(
    path.join(path.dirname(f.filename), 'other.sh'),
    '# unlisted',
  );
  assert.deepEqual(await f.read('sample/other.sh'), [
    404,
    { code: 404, message: '文件不存在' },
  ]);
  await fs.unlink(f.filename);
  assert.deepEqual(await f.read(), [404, { code: 404, message: '文件不存在' }]);
});
