const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');

test('only the default Vercel build uses the existing static backend compiler', (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ql-dev-hosting-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  fs.mkdirSync(path.join(root, 'scripts'));
  const launcher = path.join(root, 'scripts/rust-backend.sh');
  fs.copyFileSync(
    path.resolve(__dirname, '../../scripts/rust-backend.sh'),
    launcher,
  );
  for (const name of ['pnpm', 'cargo', 'docker']) {
    fs.writeFileSync(
      path.join(root, name),
      '#!/bin/sh\necho ' + name + ' "$@"\nexit 42\n',
      { mode: 0o700 },
    );
  }
  const run = (mode, env) => {
    const result = spawnSync('bash', [launcher, mode], {
      cwd: root,
      encoding: 'utf8',
      env: {
        PATH: root + path.delimiter + process.env.PATH,
        QL_RUST_SOURCE_COMMIT: 'test',
        ...env,
      },
    });
    assert.equal(result.status, 42, result.stderr);
    return result.stdout.trim();
  };
  assert.equal(run('build', { VERCEL: '1' }), 'pnpm run build:back:legacy');
  assert.match(
    run('build', { VERCEL: '1', QL_RUST_BUILD: 'native' }),
    /^cargo build --locked /,
  );
  assert.match(
    run('build', { VERCEL: '1', QL_RUST_BUILD: 'docker' }),
    /^docker run /,
  );
  assert.match(run('build', {}), /^(?:cargo build|docker run) /);
  for (const mode of ['smoke', 'benchmark'])
    assert.match(run(mode, { VERCEL: '1' }), /^(?:cargo build|docker run) /);
});
