const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const { spawnSync } = require('node:child_process');
const ts = require('typescript');

test('development launcher preserves cluster loading, decorator metadata and source locations', (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ql-dev-start-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  fs.mkdirSync(path.join(root, 'back'));
  fs.symlinkSync(
    path.resolve('node_modules'),
    path.join(root, 'node_modules'),
    'dir',
  );
  fs.copyFileSync('back/tsconfig.json', path.join(root, 'back/tsconfig.json'));
  fs.writeFileSync(
    path.join(root, 'back/app.ts'),
    `
    import 'reflect-metadata';
    import cluster from 'node:cluster';
    class Dependency {}
    function decorated(target: Function) {}
    @decorated class Consumer { constructor(dependency: Dependency) {} }
    // Deliberate type error: development startup must skip type checking.
    const value: string = 42;
    if (cluster.isPrimary) {
      cluster.fork();
      cluster.on('exit', (_worker, code) => { process.exitCode = code; });
    } else {
      console.log('FIXTURE_RESULT=' + JSON.stringify({ value,
        metadata: Reflect.getMetadata('design:paramtypes', Consumer)[0] === Dependency,
        stack: new Error('source location').stack }));
      process.disconnect!();
    }
  `,
  );
  const config = JSON.parse(fs.readFileSync('nodemon.json', 'utf8'));
  const [command, ...args] = config.execMap.ts.split(' ');
  assert.equal(command, 'node');
  const env = { ...process.env, ...config.env };
  delete env.NODE_OPTIONS;
  const result = spawnSync(process.execPath, [...args, 'back/app.ts'], {
    cwd: root,
    env,
    encoding: 'utf8',
    timeout: 20000,
  });
  assert.ifError(result.error);
  assert.equal(result.status, 0, result.stdout + result.stderr);
  const output = JSON.parse(
    result.stdout.split('FIXTURE_RESULT=')[1].split('\n')[0],
  );
  assert.equal(output.value, 42);
  assert.equal(output.metadata, true);
  assert.match(output.stack, /back[/\\]app\.ts:\d+:\d+/);
});

test('startup timing preserves results and failures with timing enabled or disabled', async (t) => {
  const loadModule = require('../helpers/load-security-module.cjs');
  const logs = [];
  const { startupStage } = loadModule('back/shared/startupTiming.ts', {
    '../loaders/logger': { info: (message) => logs.push(message) },
  });
  const original = process.env.QL_STARTUP_TIMING;
  const role = process.env.SERVICE_TYPE;
  t.after(() => {
    if (original === undefined) delete process.env.QL_STARTUP_TIMING;
    else process.env.QL_STARTUP_TIMING = original;
    if (role === undefined) delete process.env.SERVICE_TYPE;
    else process.env.SERVICE_TYPE = role;
  });
  process.env.SERVICE_TYPE = 'grpc';
  for (const enabled of ['0', '1']) {
    process.env.QL_STARTUP_TIMING = enabled;
    logs.length = 0;
    const value = {};
    const failure = new Error('startup failed');
    let calls = 0;
    assert.equal(
      await startupStage('success', async () => {
        calls++;
        return value;
      }),
      value,
    );
    await assert.rejects(
      startupStage('failure', async () => {
        calls++;
        throw failure;
      }),
      (error) => error === failure,
    );
    await assert.rejects(
      startupStage('sync-failure', () => {
        calls++;
        throw failure;
      }),
      (error) => error === failure,
    );
    assert.equal(calls, 3);
    assert.equal(logs.length, enabled === '1' ? 3 : 0);
    if (enabled === '1') {
      for (const [index, stage] of [
        'success',
        'failure',
        'sync-failure',
      ].entries()) {
        assert.match(
          logs[index],
          new RegExp(
            '^\\[boot:timing\\] grpc:' + stage + ' \\d+ms \\(PID: \\d+\\)$',
          ),
        );
      }
    }
  }
});

test('Max uses utoopack and copies Monaco to its public URL in both modes', () => {
  const source = ts.transpileModule(fs.readFileSync('.umirc.ts', 'utf8'), {
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      target: ts.ScriptTarget.ES2020,
    },
  }).outputText;
  for (const mode of ['development', 'production']) {
    const module = { exports: {} };
    new Function('require', 'module', 'exports', 'process', source)(
      (name) => {
        assert.equal(name, '@umijs/max');
        return { defineConfig: (config) => config };
      },
      module,
      module.exports,
      { env: { NODE_ENV: mode } },
    );
    const config = module.exports.default;
    assert.deepEqual(config.utoopack, {});
    assert.ok(config.plugins.includes('./scripts/utoopack-gzip.cjs'));
    assert.ok(
      config.copy.some(
        ({ from, to }) =>
          from === 'node_modules/monaco-editor/min/vs' &&
          to === 'monaco-editor/min/vs',
      ),
    );
  }
});

test('successful production builds gzip eligible JavaScript and CSS, including Monaco', async (t) => {
  const output = fs.mkdtempSync(path.join(os.tmpdir(), 'ql-frontend-gzip-'));
  t.after(() => fs.rmSync(output, { recursive: true, force: true }));
  const relative = path.join('monaco-editor', 'min', 'vs', 'loader.js');
  fs.mkdirSync(path.dirname(path.join(output, relative)), { recursive: true });
  const data = Buffer.alloc(10240, 97);
  const files = {
    [relative]: data,
    'style.css': data,
    'small.js': data.subarray(1),
    'noise.js': require('node:crypto').randomBytes(data.length),
    'logo.svg': data,
  };
  for (const [name, contents] of Object.entries(files)) {
    fs.writeFileSync(path.join(output, name), contents);
  }

  let complete;
  require('../../scripts/utoopack-gzip.cjs')({
    paths: { absOutputPath: output },
    onBuildComplete: (fn) => {
      complete = fn;
    },
  });
  await complete({ err: new Error('build failed') });
  for (const name of Object.keys(files)) {
    assert.equal(fs.existsSync(path.join(output, name + '.gz')), false);
  }
  await complete({});
  for (const name of [relative, 'style.css']) {
    const compressed = fs.readFileSync(path.join(output, name + '.gz'));
    assert.deepEqual(require('node:zlib').gunzipSync(compressed), data);
  }
  for (const name of ['small.js', 'noise.js', 'logo.svg']) {
    assert.equal(fs.existsSync(path.join(output, name + '.gz')), false);
  }
});
