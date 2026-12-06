const assert = require('node:assert/strict');
const test = require('node:test');
const fs = require('node:fs/promises');
const path = require('node:path');
const os = require('node:os');
const { spawn } = require('node:child_process');
const load = require('../helpers/load-security-module.cjs');
const { LogStreamManager } = require('../../back/shared/logStreamManager');

async function cronModel(t) {
  const { Sequelize } = require('sequelize');
  const db = new Sequelize({
    dialect: 'sqlite',
    storage: ':memory:',
    logging: false,
  });
  const model =
    require('../../back/data/executionModelDefinitions').defineCrontabModel(db);
  t.after(() => db.close());
  await db.sync();
  await model.bulkCreate(
    [1, 2].map((id) => ({ id, status: 3, command: 'ignored', log_path: '' })),
  );
  return model;
}

test(
  'manual execution captures a short child before slow status storage and flushes before release',
  { timeout: 5000 },
  async (t) => {
    const root = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-manual-'));
    t.after(() => fs.rm(root, { recursive: true, force: true }));
    const logs = new LogStreamManager(root);
    const model = await cronModel(t);
    model.sequelize.addHook('beforeQuery', async (options) => {
      if (options.type === 'BULKUPDATE')
        await new Promise((resolve) => setTimeout(resolve, 40));
    });
    let active = 0;
    let failSpawn = false;
    const CronService = load(path.resolve('back/services/cron.ts'), {
      '../config': { logPath: root },
      '../data/cron': {
        CrontabStatus: { queued: 3, running: 0, idle: 1 },
        CrontabModel: model,
      },
      '../data/runningInstance': {
        RunningInstanceModel: {},
        InstanceStatus: {},
      },
      '../config/util': { getUniqPath: async () => 'task' },
      '../config/const': { TASK_PREFIX: 'task ', QL_PREFIX: 'ql ' },
      '../schedule/client': {},
      '../cron/execution/cronLimit': {
        manualRunWithCronLimit: async (fn) => {
          active++;
          try {
            return await fn();
          } finally {
            active--;
          }
        },
      },
      '../shared/utils': {},
      '../shared/i18n': { t: (s) => s },
      '../shared/logReader': {},
      '../shared/logStreamManager': { logStreamManager: logs },
      'cross-spawn': {
        spawn: () =>
          failSpawn
            ? spawn('true', { shell: '/nonexistent-ql-manual-shell' })
            : spawn(process.execPath, [
                '-e',
                'process.stdout.write("末尾\\n")',
              ]),
      },
    }).default;
    const service = new CronService({ info() {}, error() {} });
    service.getDb = async () => ({
      id: 1,
      status: 3,
      command: 'ignored',
      log_path: '',
    });
    service.makeCommand = () => 'ignored';
    await service.runSingle(1);
    const [file] = await fs.readdir(path.join(root, 'task'));
    assert.equal(
      await fs.readFile(path.join(root, 'task', file), 'utf8'),
      '末尾\n',
    );
    assert.equal(logs.getOpenStreamCount(), 0);
    assert.equal(active, 0);
    assert.equal((await model.findByPk(1)).status, 1);
    failSpawn = true;
    await service.runSingle(1);
    assert.equal(active, 0);
    assert.equal((await model.findByPk(1)).status, 1);
  },
);

test('manual tasks sharing a directory and millisecond keep separate complete logs', async (t) => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-manual-collision-'));
  const logs = new LogStreamManager(root);
  t.after(async () => {
    await logs.closeAll();
    await fs.rm(root, { recursive: true, force: true });
  });
  const model = await cronModel(t);
  let child = 0;
  const CronService = load(path.resolve('back/services/cron.ts'), {
    dayjs: () => ({
      format: () => '2026-11-24-00-00-00-000',
      unix: () => 1795449600,
    }),
    '../config': { logPath: root },
    '../data/cron': {
      CrontabStatus: { queued: 3, running: 0, idle: 1 },
      CrontabModel: model,
    },
    '../data/runningInstance': {
      RunningInstanceModel: {},
      InstanceStatus: {},
    },
    '../config/util': { getUniqPath: async () => 'shared-script' },
    '../config/const': { TASK_PREFIX: 'task ', QL_PREFIX: 'ql ' },
    '../schedule/client': {},
    '../cron/execution/cronLimit': {
      manualRunWithCronLimit: async (fn) => fn(),
    },
    '../shared/utils': {},
    '../shared/i18n': { t: (s) => s },
    '../shared/logReader': {},
    '../shared/logStreamManager': { logStreamManager: logs },
    'cross-spawn': {
      spawn: () =>
        spawn(process.execPath, [
          '-e',
          `process.stdout.write(${JSON.stringify(`任务-${++child}\n`)});`,
        ]),
    },
  }).default;
  const errors = [];
  const service = new CronService({
    info() {},
    error: (...args) => errors.push(args),
  });
  service.getDb = async ({ id }) => ({
    id,
    status: 3,
    command: 'ignored',
    log_path: '',
  });
  service.makeCommand = () => 'ignored';
  await Promise.all([service.runSingle(1), service.runSingle(2)]);
  // A subsequent launch in the same millisecond must also get a fresh path.
  await model.update({ status: 3, log_path: '' }, { where: { id: 1 } });
  await service.runSingle(1);
  const files = await fs.readdir(path.join(root, 'shared-script'));
  assert.equal(files.length, 3);
  const contents = await Promise.all(
    files.map((file) =>
      fs.readFile(path.join(root, 'shared-script', file), 'utf8'),
    ),
  );
  assert.deepEqual(contents.sort(), ['任务-1\n', '任务-2\n', '任务-3\n']);
  assert.deepEqual(errors, []);
  assert.equal(logs.getOpenStreamCount(), 0);
});

test('independent tasks sharing a submission token and timestamp allocate distinct log paths', async (t) => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-independent-log-'));
  t.after(() => fs.rm(root, { recursive: true, force: true }));
  const paths = [];
  const CronService = load(path.resolve('back/services/cron.ts'), {
    dayjs: () => ({ format: () => '2026-11-24-00-00-00-000' }),
    '../config': { logPath: root },
    '../data/cron': {
      CrontabStatus: { queued: 3, running: 0, idle: 1 },
      CrontabModel: {
        update: async () => [1],
        sequelize: { query: async () => [] },
      },
    },
    '../data/runningInstance': { RunningInstanceModel: {}, InstanceStatus: {} },
    '../config/util': { getUniqPath: async () => 'shared-script' },
    '../config/const': {},
    '../schedule/client': {},
    '../cron/history': {
      TriggerHistory: class {
        async claimManual() {
          return 'started';
        }
        async complete() {}
      },
    },
    '../cron/execution/cronLimit': {
      manualRunWithCronLimit: async (fn) => fn(),
    },
    '../cron/execution/cronCommandProcess': {
      spawnCronCommand: (_command, _trigger, _options, outputPath) => {
        paths.push(outputPath);
        throw new Error('stop after log allocation');
      },
    },
    '../shared/utils': {},
    '../shared/i18n': { t: (s) => s },
    '../shared/logReader': {},
    '../shared/logStreamManager': {
      logStreamManager: { closeStream: async () => {} },
    },
  }).default;
  const service = new CronService({ info() {}, error() {} });
  service.getDb = async ({ id }) => ({ id, allow_multiple_instances: true });
  service.makeCommand = () => 'ignored';
  await Promise.all(
    [1, 2].map((id) =>
      service.runSingle(id, 'shared-token', `shared-token-${id}`, {
        allow_multiple_instances: true,
      }),
    ),
  );
  assert.equal(paths.length, 2);
  assert.equal(new Set(paths).size, 2);
});

test(
  'a failed startup commit never grants permission to the command',
  { timeout: 5000 },
  async (t) => {
    const root = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-start-gate-'));
    const model = await cronModel(t);
    await model.update({ queued_token: 'token' }, { where: { id: 1 } });
    await model.sequelize.query('PRAGMA foreign_keys=ON');
    await model.sequelize.query(
      'CREATE TABLE required_parent(id INTEGER PRIMARY KEY)',
    );
    await model.sequelize.query(
      'CREATE TABLE deferred_child(id INTEGER REFERENCES required_parent(id) DEFERRABLE INITIALLY DEFERRED)',
    );
    await model.sequelize.query(
      'CREATE TRIGGER fail_start_commit AFTER UPDATE OF status ON Crontabs WHEN NEW.status=0 BEGIN INSERT INTO deferred_child VALUES (1); END',
    );
    const errors = [];
    let child;
    t.after(async () => {
      child?.kill();
      await fs.rm(root, { recursive: true, force: true });
    });
    let completed = 0,
      active = 0,
      bound = 0;
    let claimTransaction;
    const { CronExecution } = load('back/cron/execution/cronExecution.ts', {
      '../../config': { logPath: root },
      '../../data/cron': {
        CrontabStatus: { queued: 3, running: 0, idle: 1 },
        CrontabModel: model,
      },
      '../../config/util': { getUniqPath: async () => 'task' },
      '../history': {
        TriggerHistory: class {
          async claimManual(_id, _snapshot, _token, _independent, transaction) {
            assert.ok(transaction, 'claim must use the startup transaction');
            claimTransaction = transaction;
            return 'started';
          }
          async bindCommand(_id, _pid, _log, transaction) {
            assert.ok(transaction, 'binding must use the status transaction');
            assert.equal(transaction, claimTransaction);
            bound++;
            return true;
          }
          async shouldStop() {
            return false;
          }
          async complete() {
            completed++;
          }
        },
      },
      './cronLimit': {
        manualRunWithCronLimit: async (fn) => {
          active++;
          try {
            return await fn();
          } finally {
            active--;
          }
        },
      },
      './cronCommandProcess': {
        releaseCronCommand: async (cp) => {
          cp.stdin.end('run\n');
        },
        spawnCronCommand: () => {
          child = spawn(process.execPath, [
            '-e',
            "process.stdin.on('data',()=>require('fs').writeFileSync(process.argv[1],'executed'));process.stdin.on('end',()=>process.exit(125));process.stdin.resume()",
            path.join(root, 'executed'),
          ]);
          return child;
        },
      },
      '../../shared/logStreamManager': {
        logStreamManager: { closeStream: async () => {} },
      },
    });
    const host = {
      getDb: async () => ({
        id: 1,
        status: 3,
        command: 'ignored',
        log_path: '',
        queued_token: 'token',
      }),
      makeCommand: () => 'ignored',
    };
    const runner = new CronExecution(
      {
        info() {},
        error(...args) {
          errors.push(args.join(' '));
        },
      },
      host,
    );
    await runner.runSingle(1, 'token', 'trigger', { command: 'ignored' });
    assert.equal(bound, 1);
    assert.match(errors.join('\n'), /foreign key/i);
    assert.equal(completed, 1);
    assert.equal(active, 0);
    await assert.rejects(fs.access(path.join(root, 'executed')), {
      code: 'ENOENT',
    });
    assert.equal(child.exitCode, 125);
  },
);

for (const denial of ['changed', 'overlap']) {
  test(
    `a ${denial} startup claim closes permission without binding or execution`,
    { timeout: 5000 },
    async (t) => {
      const root = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-denied-claim-'));
      const model = await cronModel(t);
      await model.update({ queued_token: 'token' }, { where: { id: 1 } });
      let child,
        bound = 0,
        released = 0;
      const completed = [],
        errors = [];
      t.after(async () => {
        child?.kill();
        await fs.rm(root, { recursive: true, force: true });
      });
      const { CronExecution } = load('back/cron/execution/cronExecution.ts', {
        '../../config': { logPath: root },
        '../../data/cron': {
          CrontabStatus: { queued: 3, running: 0, idle: 1 },
          CrontabModel: model,
        },
        '../../config/util': { getUniqPath: async () => 'task' },
        '../history': {
          TriggerHistory: class {
            async claimManual(
              _id,
              _snapshot,
              _token,
              _independent,
              transaction,
            ) {
              assert.ok(transaction);
              return denial;
            }
            async bindCommand() {
              bound++;
              return true;
            }
            async complete(...args) {
              completed.push(args);
            }
          },
        },
        './cronLimit': { manualRunWithCronLimit: async (fn) => fn() },
        './cronCommandProcess': {
          releaseCronCommand: async (cp) => {
            released++;
            cp.stdin.end('run\n');
          },
          spawnCronCommand: () => {
            child = spawn(process.execPath, [
              '-e',
              "process.stdin.on('data',()=>require('fs').writeFileSync(process.argv[1],'executed'));process.stdin.on('end',()=>process.exit(125));process.stdin.resume()",
              path.join(root, 'executed'),
            ]);
            return child;
          },
        },
        '../../shared/logStreamManager': {
          logStreamManager: { closeStream: async () => {} },
        },
      });
      const runner = new CronExecution(
        {
          info() {},
          error(...args) {
            errors.push(args);
          },
        },
        {
          getDb: async () => ({
            id: 1,
            status: 3,
            command: 'ignored',
            log_path: '',
            queued_token: 'token',
          }),
          makeCommand: () => 'ignored',
        },
      );
      await runner.runSingle(1, 'token', 'trigger', { command: 'ignored' });
      assert.equal(bound, 0);
      assert.equal(released, 0);
      assert.deepEqual(
        completed.map((args) => args.slice(0, 4)),
        [['trigger', 'skipped', denial, null]],
      );
      assert.deepEqual(errors, []);
      assert.equal(child.exitCode, 125);
      await assert.rejects(fs.access(path.join(root, 'executed')), {
        code: 'ENOENT',
      });
      const row = await model.findByPk(1);
      assert.equal(row.status, 1);
      assert.equal(row.queued_token, null);
    },
  );
}
