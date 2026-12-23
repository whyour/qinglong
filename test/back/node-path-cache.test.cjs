const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync, spawn } = require('node:child_process');
const helper = path.resolve('shell/node_path_cache.sh');
function fixture(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ql-node-path-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const bin = path.join(root, 'bin');
  fs.mkdirSync(bin);
  fs.symlinkSync(process.execPath, path.join(bin, 'node'));
  const calls = path.join(root, 'calls');
  fs.writeFileSync(
    path.join(bin, 'pnpm'),
    '#!/bin/bash\necho call >> "$CALLS"\n[[ "${FAIL:-0}" == 1 ]] && exit 1\nprintf "%s\\n" "${ANSWER:-/test/global/node_modules}"\n',
    { mode: 0o755 },
  );
  const env = {
    ...process.env,
    HOME: root,
    PATH: `${bin}:${process.env.PATH}`,
    dir_tmp: path.join(root, 'cache'),
    CALLS: calls,
    HELPER: helper,
  };
  const command = '. "$HELPER"; ql_get_node_global_path';
  const run = (extra = {}, code = command) =>
    spawnSync('/bin/bash', ['-uc', code], {
      cwd: root,
      env: { ...env, ...extra },
      encoding: 'utf8',
    });
  const count = () =>
    fs.existsSync(calls)
      ? fs.readFileSync(calls, 'utf8').trim().split('\n').length
      : 0;
  return { root, bin, env, command, run, count };
}
test('warm cache avoids pnpm, preserves spaces, and never evaluates cached text', (t) => {
  const f = fixture(t);
  const answer = '/test/path with spaces/$(touch injected)';
  assert.equal(f.run({ ANSWER: answer }).stdout.trim(), answer);
  assert.equal(f.run({ ANSWER: '/different' }).stdout.trim(), answer);
  assert.equal(f.count(), 1);
  assert.equal(fs.existsSync(path.join(f.root, 'injected')), false);
});
test('config, environment, cwd, and executable changes invalidate discovery', (t) => {
  const f = fixture(t);
  f.run();
  fs.writeFileSync(path.join(f.root, '.npmrc'), 'global-dir=/other\n');
  f.run();
  assert.equal(f.count(), 2);
  f.run({ npm_config_global_dir: '/third' });
  assert.equal(f.count(), 3);
  f.run({ PNPM_HOME: '/fourth' });
  assert.equal(f.count(), 4);
  fs.mkdirSync(path.join(f.root, 'child'));
  f.run({}, 'cd child; ' + f.command);
  assert.equal(f.count(), 5);
  f.run();
  const before = f.count();
  fs.appendFileSync(path.join(f.bin, 'pnpm'), '# upgrade\n');
  f.run();
  assert.equal(f.count(), before + 1);
});
test('alternating Node/crond working directories retain independent cached roots', (t) => {
  const f = fixture(t);
  fs.mkdirSync(path.join(f.root, 'child'));
  fs.writeFileSync(path.join(f.root, 'child', '.npmrc'), 'global-dir=/child\n');
  for (let i = 0; i < 4; i++) {
    assert.equal(
      f.run({ ANSWER: '/parent/modules' }).stdout.trim(),
      '/parent/modules',
    );
    assert.equal(
      f
        .run({ ANSWER: '/child/modules' }, 'cd child; ' + f.command)
        .stdout.trim(),
      '/child/modules',
    );
  }
  assert.equal(
    f.count(),
    2,
    'each working directory should discover only once',
  );
  assert.equal(
    fs.readdirSync(f.env.dir_tmp).filter((x) => x.endsWith('.cache')).length,
    2,
  );
});
test('refresh retires old per-environment records without removing locks or unrelated files', (t) => {
  const f = fixture(t);
  fs.mkdirSync(f.env.dir_tmp);
  const prefix = `pnpm-root-${process.getuid()}`;
  const names = [`${prefix}-1-2.cache`, `${prefix}.lock`, 'unrelated.cache'];
  const old = new Date(Date.now() - 2 * 60 * 60 * 1000);
  for (const name of names) {
    const file = path.join(f.env.dir_tmp, name);
    fs.writeFileSync(file, '');
    fs.utimesSync(file, old, old);
  }
  assert.equal(f.run().status, 0);
  assert.equal(fs.existsSync(path.join(f.env.dir_tmp, names[0])), false);
  for (const name of names.slice(1))
    assert.ok(fs.existsSync(path.join(f.env.dir_tmp, name)));
});
test('expired or malformed records refresh and failed lookups are not cached', (t) => {
  const f = fixture(t);
  f.run();
  const file = path.join(
    f.env.dir_tmp,
    fs.readdirSync(f.env.dir_tmp).find((name) => name.endsWith('.cache')),
  );
  let lines = fs.readFileSync(file, 'utf8').split('\n');
  lines[1] = '0';
  fs.writeFileSync(file, lines.join('\n'));
  f.run();
  assert.equal(f.count(), 2);
  fs.writeFileSync(file, lines[0] + '\n08\n/incorrect\n');
  assert.equal(f.run().status, 0);
  assert.equal(f.count(), 3);
  fs.writeFileSync(file, lines[0]);
  assert.equal(f.run().status, 0);
  assert.equal(f.count(), 4);
  fs.rmSync(file);
  assert.equal(f.run({ FAIL: '1' }).status, 1);
  assert.equal(fs.existsSync(file), false);
  assert.equal(f.run().status, 0);
  assert.equal(f.count(), 6);
});
test('disabled or unavailable cache falls back without changing discovery output', (t) => {
  const f = fixture(t);
  for (let i = 0; i < 2; i++)
    assert.equal(
      f.run({ QL_NODE_PATH_CACHE: '0' }).stdout.trim(),
      '/test/global/node_modules',
    );
  assert.equal(f.count(), 2);
  assert.equal(fs.existsSync(f.env.dir_tmp), false);
  const blocked = path.join(f.root, 'file');
  fs.writeFileSync(blocked, '');
  assert.equal(
    f.run({ dir_tmp: blocked }).stdout.trim(),
    '/test/global/node_modules',
  );
  assert.equal(f.count(), 3);
});
test('concurrent refreshes publish complete records and do not overwrite symlink targets', async (t) => {
  const f = fixture(t);
  await Promise.all(
    Array.from(
      { length: 8 },
      () =>
        new Promise((resolve, reject) => {
          const p = spawn('/bin/bash', ['-uc', f.command], {
            cwd: f.root,
            env: f.env,
          });
          let out = '';
          p.stdout.on('data', (c) => (out += c));
          p.once('error', reject);
          p.once('close', (code) => {
            try {
              assert.equal(code, 0);
              assert.equal(out.trim(), '/test/global/node_modules');
              resolve();
            } catch (e) {
              reject(e);
            }
          });
        }),
    ),
  );
  const before = f.count();
  f.run();
  assert.equal(f.count(), before);
  const files = fs
    .readdirSync(f.env.dir_tmp)
    .filter((file) => file.endsWith('.cache'));
  assert.equal(files.length, 1);
  const file = path.join(f.env.dir_tmp, files[0]);
  fs.rmSync(file);
  const victim = path.join(f.root, 'victim');
  fs.writeFileSync(victim, 'unchanged');
  fs.symlinkSync(victim, file);
  assert.equal(f.run().status, 0);
  assert.equal(fs.readFileSync(victim, 'utf8'), 'unchanged');
  assert.equal(fs.lstatSync(file).isSymbolicLink(), false);
});

test('task entry tolerates discovery failure with errexit enabled', (t) => {
  const f = fixture(t);
  const source = fs.readFileSync(path.resolve('shell/otask.sh'), 'utf8');
  const start = source.indexOf('append_node_dependency_path() {');
  const end = source.indexOf('\nenter_script_workdir()', start);
  const script =
    source.slice(start, end) +
    '\nappend_node_dependency_path; printf "continued:%s" "$NODE_PATH"';
  for (const dir of [path.dirname(helper), f.root]) {
    const r = f.run(
      {
        FAIL: '1',
        dir_shell: dir,
        dir_dep: '/legacy/deps',
        NODE_PATH: '/existing',
      },
      'set -e; ' + script,
    );
    assert.equal(r.status, 0, r.stderr);
    assert.equal(r.stdout, 'continued:/existing:/legacy/deps');
  }
});

test('compile cache is private, scoped to discovery, and preserves caller state', (t) => {
  const f = fixture(t);
  fs.writeFileSync(
    path.join(f.bin, 'pnpm'),
    '#!/bin/bash\nprintf "%s\\n" "${NODE_COMPILE_CACHE-unset}" >> "$CALLS"\numask >> "$CALLS"\n[[ -e /dev/fd/9 ]] && echo inherited-lock >> "$CALLS"\nprintf "/test/global/node_modules\\n"\n',
    { mode: 0o755 },
  );
  const code =
    'unset NODE_COMPILE_CACHE NODE_DISABLE_COMPILE_CACHE NODE_V8_COVERAGE; umask 027; ' +
    f.command +
    '; printf "parent:%s:" "${NODE_COMPILE_CACHE-unset}"; umask';
  const r = f.run({}, code);
  assert.equal(r.status, 0, r.stderr);
  assert.equal(r.stdout, '/test/global/node_modules\nparent:unset:0027\n');
  const dir = path.join(f.env.dir_tmp, `pnpm-compile-${process.getuid()}`);
  assert.equal(fs.statSync(dir).mode & 0o777, 0o700);
  assert.deepEqual(fs.readFileSync(f.env.CALLS, 'utf8').trim().split('\n'), [
    dir,
    '0027',
  ]);
});

test('compile cache respects explicit settings, coverage, and unsafe destinations', (t) => {
  const f = fixture(t);
  fs.writeFileSync(
    path.join(f.bin, 'pnpm'),
    '#!/bin/bash\nprintf "%s\\n" "${NODE_COMPILE_CACHE-unset}"\nexit "${FAIL:-0}"\n',
    { mode: 0o755 },
  );
  const command =
    'unset NODE_COMPILE_CACHE NODE_DISABLE_COMPILE_CACHE NODE_V8_COVERAGE; . "$HELPER"; ';
  for (const [setting, answer] of [
    ['NODE_COMPILE_CACHE="/explicit path"', '/explicit path'],
    ['NODE_COMPILE_CACHE=""', ''],
    ['NODE_DISABLE_COMPILE_CACHE=1', 'unset'],
    ['NODE_V8_COVERAGE="/coverage path"', 'unset'],
  ]) {
    const r = f.run(
      {},
      command + 'export ' + setting + '; ql_discover_node_global_path',
    );
    assert.equal(r.status, 0, r.stderr);
    assert.equal(r.stdout, answer + '\n');
    assert.equal(fs.existsSync(f.env.dir_tmp), false);
  }
  fs.mkdirSync(f.env.dir_tmp);
  const dir = path.join(f.env.dir_tmp, `pnpm-compile-${process.getuid()}`);
  const target = path.join(f.root, 'target');
  fs.mkdirSync(target);
  fs.symlinkSync(target, dir);
  assert.equal(
    f.run({}, command + 'ql_discover_node_global_path').stdout,
    'unset\n',
  );
  assert.deepEqual(fs.readdirSync(target), []);
  fs.unlinkSync(dir);
  fs.mkdirSync(dir, { mode: 0o755 });
  assert.equal(
    f.run({}, command + 'ql_discover_node_global_path').stdout,
    'unset\n',
  );
  fs.chmodSync(dir, 0o700);
  assert.equal(
    f.run({ FAIL: '17' }, command + 'ql_discover_node_global_path').status,
    17,
  );
});

test('mixed-case npm config and Node options select independent cache entries', (t) => {
  const f = fixture(t);
  for (const env of [
    {},
    { Npm_Config_Global_Dir: '/custom' },
    { Npm_Config_Global_Dir: '/second' },
    { NODE_OPTIONS: '--jitless' },
    {},
  ]) {
    assert.equal(f.run(env).stdout.trim(), '/test/global/node_modules');
  }
  assert.equal(f.count(), 4);
});

test('automatic JS preload does not run while discovering pnpm paths', (t) => {
  const f = fixture(t);
  const source = fs.readFileSync(path.resolve('shell/otask.sh'), 'utf8');
  const check = ['append_node_dependency_path', 'check_file']
    .map((name) => {
      const start = source.indexOf(name + '() {');
      return source.slice(start, source.indexOf('\n}', start) + 2);
    })
    .join('\n');
  const preload = path.join(f.root, 'pre load.js');
  const file = path.join(f.root, 'env.sh');
  fs.writeFileSync(file, 'export npm_config_global_dir=/custom\n');
  fs.writeFileSync(
    path.join(f.bin, 'pnpm'),
    '#!/bin/bash\nprintf "%s\\n" "$NODE_OPTIONS" >> "$CALLS"\necho /globals\n',
  );
  const r = f.run(
    {
      file_preload_js: preload,
      file_env: file,
      dir_shell: path.dirname(helper),
      dir_dep: '/deps',
      NODE_PATH: '/existing',
      NODE_OPTIONS: '--jitless',
      PYTHONPATH: '/python',
    },
    check +
      '\nget_env_array() { :; }; check_file test.js; printf "%s\\n" "$NODE_PATH" "$NODE_OPTIONS" "$QL_NODE_GLOBAL_PATH" "$PREV_NODE_OPTIONS"',
  );
  assert.equal(r.status, 0, r.stderr);
  assert.equal(fs.readFileSync(f.env.CALLS, 'utf8'), '--jitless\n');
  assert.deepEqual(r.stdout.trim().split('\n'), [
    '/existing:/deps:/globals',
    `-r "${preload}" --jitless`,
    '/globals',
    '--jitless',
  ]);
});
