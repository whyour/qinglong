const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const ts = require('typescript');
const source = fs.readFileSync('back/app.ts', 'utf8');
const compiled = ts.transpileModule(
  source.slice(0, source.indexOf('\nconst app = new Application();')) +
    '\nmodule.exports = Application;',
  {
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      target: ts.ScriptTarget.ES2022,
      esModuleInterop: true,
    },
  },
).outputText;

function fixture(options = {}) {
  const calls = [];
  const runtime = {
    env: { QL_CONTAINER: 'true', ...options.env },
    execArgv: options.args ?? ['--enable-source-maps'],
    versions: { node: options.version ?? '24.18.1' },
    constrainedMemory: () => options.memory ?? 1536 * 1024 ** 2,
  };
  const cluster = {
    settings: {},
    setupPrimary(settings) {
      Object.assign(this.settings, settings);
    },
    fork(env) {
      if (options.fail) throw new Error('fork failed');
      calls.push({
        args: [...(this.settings.execArgv ?? runtime.execArgv)],
        env: { ...env },
      });
      return {
        id: calls.length,
        process: { pid: calls.length + 100 },
        on() {},
      };
    },
  };
  const module = { exports: {} };
  vm.runInNewContext(compiled, {
    module,
    exports: module.exports,
    process: runtime,
    require: (name) => (name === 'cluster' ? cluster : {}),
  });
  return { app: new module.exports(), runtime, cluster, calls };
}

test('HTTP startup and restart get a bounded nursery without leaking flags to gRPC or task environment', () => {
  const { app, calls, runtime, cluster } = fixture();
  for (const role of ['grpc', 'http', 'grpc', 'http']) app.forkWorker(role);
  assert.deepEqual(
    calls.map((x) => x.args),
    [
      ['--enable-source-maps'],
      ['--enable-source-maps', '--max-semi-space-size=16'],
      ['--enable-source-maps'],
      ['--enable-source-maps', '--max-semi-space-size=16'],
    ],
  );
  assert.deepEqual(cluster.settings.execArgv, runtime.execArgv);
  assert.equal(runtime.env.NODE_OPTIONS, undefined);
  assert.ok(calls.every((x) => !Object.hasOwn(x.env, 'NODE_OPTIONS')));
});

test('explicit nursery settings, small containers and older Node keep their runtime policy', () => {
  for (const options of [
    { args: ['--max-semi-space-size=32'] },
    { args: ['--min_semi_space_size', '16'] },
    { env: { NODE_OPTIONS: '--max_semi_space_size=16' } },
    { env: { NODE_OPTIONS: '"--max-semi-space-size=16"' } },
    { env: { QL_CONTAINER: 'false' } },
    { memory: 512 * 1024 ** 2 },
    { memory: 0 },
    { version: '22.20.0' },
  ]) {
    const { app, calls, runtime } = fixture(options);
    app.forkWorker('http');
    assert.deepEqual(calls[0].args, runtime.execArgv);
  }
});

test('failed HTTP fork restores primary settings before any replacement worker', () => {
  const { app, cluster, runtime } = fixture({ fail: true });
  assert.throws(() => app.forkWorker('http'), /fork failed/);
  assert.deepEqual(cluster.settings.execArgv, runtime.execArgv);
});
