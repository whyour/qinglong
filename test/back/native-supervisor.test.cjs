const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const os = require('node:os');
const path = require('node:path');
const { once } = require('node:events');
const {
  spawnCronCommand,
} = require('../../back/cron/execution/cronCommandProcess');
const { shellQuote } = require('../../back/shared/shellQuote');
const { spawnSync } = require('node:child_process');
const {
  receiptPath,
  readExit,
} = require('../../back/cron/settlement/exitReceipt.cjs');

const enabled =
  process.platform === 'linux' && process.env.QL_NATIVE_SUPERVISOR === '1';

test(
  'native signal receipts use the target Python signal ABI and checksum',
  { skip: !enabled, timeout: 15000 },
  async (t) => {
    const root = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-native-signals-'));
    const prior = process.env.QL_DATA_DIR;
    process.env.QL_DATA_DIR = root;
    t.after(async () => {
      if (prior === undefined) delete process.env.QL_DATA_DIR;
      else process.env.QL_DATA_DIR = prior;
      await fs.rm(root, { recursive: true, force: true });
    });
    const probe = spawnSync(
      'python3',
      [
        '-I',
        '-S',
        '-c',
        'import signal,json; print(json.dumps({s: int(getattr(signal,s)) for s in ["SIGTERM","SIGPIPE","SIGRTMIN","SIGRTMAX"]}))',
      ],
      { encoding: 'utf8' },
    );
    assert.equal(probe.status, 0, probe.stderr);
    for (const [signal, number] of Object.entries(JSON.parse(probe.stdout))) {
      const id = `native-${signal.toLowerCase()}`;
      const child = spawnCronCommand(
        `kill -${number} $$`,
        id,
        undefined,
        path.join(root, 'log'),
      );
      const closed = once(child, 'close');
      child.stdin.end('run\n');
      await closed;
      const receipt = await readExit(id, receiptPath(id));
      assert.equal(receipt.signal, signal);
      assert.equal(receipt.code, null);
      assert.equal(receipt.version, 1);
    }
  },
);

for (const permit of ['', 'run', 'run\nextra', 'xxxxxrun\n']) {
  test(
    `native supervisor rejects the entire malformed permit ${JSON.stringify(
      permit,
    )}`,
    { skip: !enabled, timeout: 15000 },
    async (t) => {
      const root = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-native-gate-'));
      const prior = process.env.QL_DATA_DIR;
      process.env.QL_DATA_DIR = root;
      t.after(async () => {
        if (prior === undefined) delete process.env.QL_DATA_DIR;
        else process.env.QL_DATA_DIR = prior;
        await fs.rm(root, { recursive: true, force: true });
      });
      const child = spawnCronCommand(
        `touch ${shellQuote(path.join(root, 'executed'))}`,
        'native-gate',
        undefined,
        path.join(root, 'log'),
      );
      t.after(() => child.kill('SIGKILL'));
      const closed = once(child, 'close');
      await once(child, 'spawn');
      assert.match(
        await fs.readlink(`/proc/${child.pid}/exe`),
        /cron-command-native$/,
      );
      child.stdin.end(permit);
      assert.equal((await closed)[0], 125);
      await assert.rejects(fs.access(path.join(root, 'executed')), {
        code: 'ENOENT',
      });
      await assert.rejects(fs.access(path.join(root, 'log')), {
        code: 'ENOENT',
      });
    },
  );
}

for (const redirected of [false, true]) {
  test(
    `native supervisor retains the execution until background descendants exit (redirected=${redirected})`,
    { skip: !enabled, timeout: 15000 },
    async (t) => {
      const root = await fs.mkdtemp(
        path.join(os.tmpdir(), 'ql-native-descendant-'),
      );
      const prior = process.env.QL_DATA_DIR;
      process.env.QL_DATA_DIR = root;
      t.after(async () => {
        if (prior === undefined) delete process.env.QL_DATA_DIR;
        else process.env.QL_DATA_DIR = prior;
        await fs.rm(root, { recursive: true, force: true });
      });
      const done = path.join(root, 'done');
      const command = `(sleep 0.4; printf '尾行\\n'; touch ${shellQuote(
        done,
      )}) ${redirected ? '>/dev/null 2>&1' : ''} & exit 17`;
      const child = spawnCronCommand(
        command,
        'native-descendant',
        undefined,
        path.join(root, 'log'),
      );
      t.after(() => child.kill('SIGKILL'));
      const closed = once(child, 'close');
      child.stdin.end('run\n');
      assert.equal((await closed)[0], 17);
      await fs.access(done);
      assert.equal(
        await fs.readFile(path.join(root, 'log'), 'utf8'),
        redirected ? '' : '尾行\n',
      );
    },
  );
}
