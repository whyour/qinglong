const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const os = require('node:os');
const path = require('node:path');
const { execFile } = require('node:child_process');
const { promisify } = require('node:util');
const load = require('../helpers/load-security-module.cjs');
const execute = promisify(execFile);

async function publication(rows) {
  let contents;
  const { SystemCronAdapter } = load('back/cron/scheduling/systemCron.ts', {
    '../../config/index': { crontabFile: '/unused' },
    '../../data/cron': { CrontabModel: { sequelize: {} } },
    '../../schedule/client': { readiness: { invalidate() {} } },
    '../../shared/utils': {
      writeFileWithLock: async (_, text) => {
        contents = text;
      },
    },
    './systemScheduleAudit': {
      stageSystemPlan: async () => 1,
      confirmSystemPlan: async () => {},
    },
    child_process: { execFileSync() {} },
  });
  await new SystemCronAdapter({ error() {} }).publish(
    rows,
    () => 'system',
    (row) => row.command,
  );
  return contents;
}

test('system crontab carries comments, multiline commands, percent and literal backslashes without changing execution', async (t) => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-system-command-'));
  t.after(() => fs.rm(root, { recursive: true, force: true }));
  const bin = path.join(root, 'bin');
  await fs.mkdir(bin);
  // Only the receipt transport is stubbed; execute the published command through
  // the real POSIX shell, Bash supervisor and its exit-code propagation.
  await fs.writeFile(
    path.join(bin, 'node'),
    '#!/bin/sh\nif [ "$1" = -p ]; then echo test-uuid; else echo "$2" >> "$TRACE"; fi\n',
    { mode: 0o755 },
  );
  const commands = [
    ['printf first # trailing comment\nprintf second', 'firstsecond', 0],
    ["printf '%s' '中文 # 100% \\n \\c'; exit 17", '中文 # 100% \\n \\c', 17],
    ["printf '%s' \"it's literal\"", "it's literal", 0],
  ];
  commands.push(["printf '%s' '#100%007 \\0123'", '#100%007 \\0123', 0]);
  for (const [command, output, status] of commands) {
    const file = await publication([{ id: 7, schedule: '* * * * *', command }]);
    const lines = file.trimEnd().split('\n');
    assert.equal(lines.length, 1, 'one physical line per crontab entry');
    let shell = lines[0].replace(/^\* \* \* \* \* /, '');
    assert.ok(
      !shell.includes('#'),
      'BusyBox strips comments before shell quoting',
    );
    assert.equal(
      shell.replace('date +\\%s', '').includes('%'),
      false,
      'only the escaped dispatch clock contains percent',
    );
    // crond removes the escape from its literal percent before invoking a shell.
    shell = shell.replace('date +\\%s', 'date +%s');
    const trace = path.join(root, 'trace');
    await fs.writeFile(trace, '');
    let result;
    try {
      result = await execute('/bin/sh', ['-c', shell], {
        env: {
          ...process.env,
          QL_DIR: process.cwd(),
          TRACE: trace,
          PATH: bin + ':' + process.env.PATH,
        },
        timeout: 10000,
      });
      result.code = 0;
    } catch (error) {
      result = error;
    }
    assert.equal(result.code, status, result.stderr);
    assert.equal(result.stdout, output);
    assert.equal(await fs.readFile(trace, 'utf8'), 'start\nfinish\n');
  }
});

test('disabled and Node-scheduled multiline commands cannot inject another crontab entry', async () => {
  for (const row of [
    { id: 8, schedule: '* * * * *', isDisabled: 1 },
    { id: 9, schedule: '* * * * * *' },
  ]) {
    const file = await publication([
      {
        ...row,
        command: 'echo disabled\n* * * * * echo injected\r\necho last',
      },
    ]);
    assert.equal(file.trimEnd().split('\n').length, 1);
    assert.ok(file.startsWith('# '));
    assert.ok(!file.includes('\r'));
  }
});

test('subscription registration reads encoded and legacy supervisor operands with exact identity', async (t) => {
  const root = await fs.mkdtemp(
    path.join(os.tmpdir(), 'ql-system-subscription-'),
  );
  t.after(() => fs.rm(root, { recursive: true, force: true }));
  const name = "owner_repo/中文 what's #100%.js";
  const { shellQuote } = require('../../back/shared/shellQuote');
  const command = `QL_CRON_REVISION=123 real_time=false ID=7 task ${shellQuote(
    name,
  )} # note\necho tail`;
  const encoded = await publication([
    { id: 7, schedule: '* * * * *', command },
  ]);
  const legacy = `* * * * * ID=7 QL_TRIGGER_SOURCE=system bash "$QL_DIR/shell/system-cron.sh" ${shellQuote(
    command.replace(/\n.*/, ''),
  )}\n`;
  // Retain parsing compatibility with the first escaped candidate format.
  const previousEncoded = encoded
    .replace('--command-octal', '--command-escaped')
    .replace(/\\0([0-7]{3})/g, '\\$1');
  for (const contents of [encoded, previousEncoded, legacy]) {
    const file = path.join(root, 'crontab');
    await fs.writeFile(file, contents);
    const { stdout } = await execute('python3', [
      'shell/subscription-files.py',
      'registered',
      file,
      'task',
      'owner_repo',
      'repo',
    ]);
    assert.equal(stdout, `7\t${name}\t123\n`);
  }
});
