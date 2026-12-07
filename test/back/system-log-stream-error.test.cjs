const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const path = require('node:path');
const os = require('node:os');
const { Writable } = require('node:stream');
const load = require('../helpers/load-security-module.cjs');

async function fixture(t, listing) {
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
