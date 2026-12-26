const test = require('node:test');
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');

test('both launchers honor the same BACK_PORT before Umi loads its environment', (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ql-dev-ports-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const scripts = path.join(root, 'scripts');
  fs.mkdirSync(scripts);
  const launcher = path.join(scripts, 'rust-backend.sh');
  fs.copyFileSync(
    path.resolve(__dirname, '../../scripts/rust-backend.sh'),
    launcher,
  );
  // Stand-ins print the actual proxy environment and Docker publish argument.
  const binary = path.join(root, '.tmp/rust-dev/target/debug/qinglong-server');
  fs.mkdirSync(path.dirname(binary), { recursive: true });
  fs.writeFileSync(binary, '', { mode: 0o700 });
  fs.writeFileSync(
    path.join(root, 'max'),
    '#!/bin/sh\ntest "$1" = dev && echo "$QL_DEV_BACK_PORT"\n',
    { mode: 0o700 },
  );
  fs.writeFileSync(
    path.join(root, 'docker'),
    '#!/bin/sh\nwhile [ "$#" -gt 0 ]; do if [ "$1" = "--publish" ]; then echo "$2"; break; fi; shift; done\n',
    { mode: 0o700 },
  );
  const run = (mode, port) =>
    spawnSync('bash', [launcher, mode], {
      cwd: root,
      encoding: 'utf8',
      env: {
        PATH: root + path.delimiter + process.env.PATH,
        QL_RUST_SOURCE_COMMIT: 'test',
        BACK_PORT: port,
      },
    });
  for (const [file, port, expected] of [
    [null, undefined, '5700'],
    ['.env', undefined, '5701'],
    ['.env.local', undefined, '5702'],
    [null, '5703', '5703'],
  ]) {
    if (file)
      fs.writeFileSync(path.join(root, file), 'BACK_PORT=' + expected + '\n');
    const front = run('front', port);
    const back = run('dev', port);
    assert.equal(front.status, 0, front.stderr);
    assert.equal(back.status, 0, back.stderr);
    assert.equal(front.stdout.trim(), expected);
    assert.equal(
      back.stdout.trim().split('\n').at(-1),
      '127.0.0.1:' + expected + ':5700',
    );
  }
  for (const mode of ['front', 'dev'])
    assert.equal(run(mode, '65536').status, 2);
});
