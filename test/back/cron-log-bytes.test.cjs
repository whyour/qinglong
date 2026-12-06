const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const path = require('node:path');
const os = require('node:os');
const load = require('../helpers/load-security-module.cjs');

test('task byte logs retain status, scoped lookups and stored-path validation', async (t) => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-cron-byte-'));
  t.after(() => fs.rm(root, { recursive: true, force: true }));
  const logs = path.join(root, 'log');
  await fs.mkdir(logs);
  await fs.writeFile(path.join(logs, 'run.log'), '日志🚀\n'.repeat(20000));
  await fs.writeFile(path.join(root, 'outside.log'), 'private');
  await fs.symlink(path.join(root, 'outside.log'), path.join(logs, 'escape'));
  let doc = { status: 1, log_path: 'run.log' };
  const lookups = [];
  const { CronLogReader } = load('back/cron/queries/cronLog.ts', {
    '../../config/index': { logPath: logs },
    '../../data/cron': {
      CrontabStatus: { idle: 1, running: 0, queued: 3 },
      CrontabModel: { sequelize: {} },
    },
    '../../data/runningInstance': {
      InstanceStatus: { running: 0 },
      RunningInstanceModel: {
        findOne: async ({ where }) => {
          lookups.push(where);
          return where.id === 23 && where.cron_id === 7
            ? { status: 1, log_path: 'run.log' }
            : null;
        },
      },
    },
    '../../shared/i18n': { t: (text) => text },
    '../../shared/utils': {
      fileExist: (file) =>
        fs.access(file).then(
          () => true,
          () => false,
        ),
    },
    './triggerQueries': {
      TriggerQueries: class {
        async visibleTriggers(id, ids) {
          lookups.push({ id, ids });
          return id === 7 && ids[0] === 'own'
            ? [{ state: 'finished', log_path: 'run.log' }]
            : [];
        }
      },
    },
  });
  const reader = new CronLogReader(async (id) => {
    assert.equal(id, 7);
    return doc;
  });
  const compare = async (options = {}) => {
    const text = await reader.log(7, options);
    const bytes = await reader.log(7, options, true);
    assert.ok(Buffer.isBuffer(bytes.content));
    assert.deepEqual(
      { ...bytes, content: bytes.content.toString('utf8') },
      text,
    );
    return bytes;
  };
  for (const value of [
    { status: 1, log_path: 'run.log' },
    { status: 0, log_path: 'run.log' },
    { status: 3, log_path: 'run.log' },
    { status: 1, log_path: 'missing.log' },
    { status: 0, log_path: 'missing.log' },
    { status: 1, log_path: '/dev/null' },
  ]) {
    doc = value;
    await compare();
  }
  doc = { status: 1, log_path: 'run.log' };
  await compare({ previousPath: 'old.log', offset: 100, follow: true });
  assert.equal((await compare({ triggerId: 'own' })).status, 'completed');
  assert.equal((await compare({ triggerId: 'foreign' })).status, 'notFound');
  assert.equal((await compare({ instanceId: 23 })).status, 'completed');
  assert.equal((await compare({ instanceId: 24 })).status, 'notFound');
  assert.deepEqual(lookups.slice(-4), [
    { id: 23, cron_id: 7 },
    { id: 23, cron_id: 7 },
    { id: 24, cron_id: 7 },
    { id: 24, cron_id: 7 },
  ]);
  for (const log_path of ['../outside.log', 'escape']) {
    doc = { status: 1, log_path };
    await assert.rejects(reader.log(7, {}, true), { status: 400 });
  }
});
