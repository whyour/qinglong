const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const fileFs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const os = require('node:os');
const { Writable } = require('node:stream');
const load = require('../helpers/load-security-module.cjs');

async function fixture(t, listing, mocks = {}) {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-system-log-read-'));
  t.after(() => fs.rm(root, { recursive: true, force: true }));
  const SystemService = load('back/services/system.ts', {
    '../config': { systemLogPath: root },
    '../config/const': {},
    '../config/util': { readDirs: async () => listing(root) },
    '../data/dependence': {},
    '../shared/notificationAudit': {},
    '../data/notify': {},
    '../data/system': {},
    '../cron/execution/cronLimit': {},
    '../schedule/client': {},
    '../shared/i18n': { t: (x) => x },
    './notify': class {},
    './schedule': class {},
    './sock': class {},
    ...mocks,
  }).default;
  return { root, service: new SystemService({}, {}, {}) };
}

function response() {
  const chunks = [];
  const res = new Writable({
    write(chunk, _encoding, callback) {
      chunks.push(chunk);
      callback();
    },
  });
  res.set = () => res;
  res.done = new Promise((resolve) => {
    let error;
    res.on('error', (err) => (error = err));
    res.on('close', () =>
      resolve({ body: Buffer.concat(chunks).toString(), error }),
    );
  });
  return res;
}

test('reading system logs aborts the response when a listed log vanished', async (t) => {
  // The listing names a log that is rotated away before it is opened.
  const { service } = await fixture(t, (root) => [
    {
      title: 'gone.log',
      createTime: Date.now(),
      size: 16,
      path: path.join(root, 'gone.log'),
    },
  ]);
  const res = response();
  await service.getSystemLog(res, {});
  const { error } = await res.done;
  assert.equal(error?.code, 'ENOENT');
});

test('reading system logs still streams every listed log', async (t) => {
  const { root, service } = await fixture(t, (dir) => [
    { title: 'b.log', createTime: Date.now(), size: 4 },
    { title: 'a.log', createTime: Date.now(), size: 4 },
  ]);
  await fs.writeFile(path.join(root, 'a.log'), 'aaaa');
  await fs.writeFile(path.join(root, 'b.log'), 'bbbb');
  const res = response();
  await service.getSystemLog(res, {});
  const { body, error } = await res.done;
  assert.equal(error, undefined);
  assert.equal(body, 'aaaabbbb');
});

test(
  'disconnecting a system log download closes its file and skips later logs',
  { timeout: 5000 },
  async (t) => {
    const opened = [];
    const { root, service } = await fixture(
      t,
      () => [
        { title: 'later.log', createTime: Date.now(), size: 4 },
        { title: 'large.log', createTime: Date.now(), size: 256 * 1024 },
      ],
      {
        fs: {
          ...fileFs,
          createReadStream(file, options) {
            const stream = fileFs.createReadStream(file, {
              ...options,
              highWaterMark: 1024,
            });
            // Keep a real file open until the client disconnects, independently of
            // socket buffer sizes or how quickly this machine can read the file.
            stream.once('data', () => stream.pause());
            const closed = new Promise((resolve) =>
              stream.once('close', resolve),
            );
            opened.push({ file, stream, closed });
            return stream;
          },
        },
      },
    );
    await fs.writeFile(
      path.join(root, 'large.log'),
      Buffer.alloc(256 * 1024, 65),
    );
    await fs.writeFile(path.join(root, 'later.log'), 'next');
    let responseClosed;
    const server = http.createServer((req, res) => {
      responseClosed = new Promise((resolve) => res.once('close', resolve));
      res.set = (headers) => {
        for (const [name, value] of Object.entries(headers))
          res.setHeader(name, value);
        return res;
      };
      service.getSystemLog(res, {}).catch((error) => res.destroy(error));
    });
    t.after(async () => {
      for (const { stream } of opened) stream.destroy();
      await Promise.all(opened.map(({ closed }) => closed));
      server.closeAllConnections();
      await new Promise((resolve) => server.close(resolve));
    });
    await new Promise((resolve, reject) => {
      server.once('error', reject);
      server.listen(0, '127.0.0.1', resolve);
    });
    const received = await new Promise((resolve, reject) => {
      const request = http.get(
        { host: '127.0.0.1', port: server.address().port },
        (res) => {
          res.once('data', (chunk) => {
            res.destroy();
            resolve(chunk.length);
          });
          res.on('error', reject);
        },
      );
      request.on('error', reject);
      t.after(() => request.destroy());
    });
    assert.ok(received > 0 && received < 256 * 1024);
    await responseClosed;
    assert.equal(opened.length, 1);
    const { stream, closed } = opened[0];
    assert.equal(
      stream.destroyed,
      true,
      'disconnect must destroy the active read stream',
    );
    await closed;
    assert.equal(stream.closed, true);
    assert.equal(stream.fd, null);
    assert.deepEqual(
      opened.map(({ file }) => path.basename(file)),
      ['large.log'],
    );
  },
);

test('a system log viewer disconnected during listing never opens a log', async (t) => {
  let finishListing;
  const listing = new Promise((resolve) => {
    finishListing = resolve;
  });
  const { service } = await fixture(t, () => listing, {
    fs: {
      ...fileFs,
      createReadStream() {
        assert.fail('a disconnected response must not open a log');
      },
    },
  });
  const res = response();
  const reading = service.getSystemLog(res, {});
  res.destroy();
  await res.done;
  finishListing([{ title: 'later.log', createTime: Date.now(), size: 4 }]);
  await reading;
});
