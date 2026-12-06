const fs = require('node:fs/promises');
const path = require('node:path');
const os = require('node:os');
const { execFileSync } = require('node:child_process');

const scenarios = [
  { name: 'relative interpreter cwd', external: true, interpreterCwd: '.' },
  { name: 'default data', external: false },
  { name: 'external data with Unicode and quotes', external: true },
  { name: 'nested subscription script', external: true, nested: true },
  { name: 'symlink to external script', external: false, symlink: true },
  {
    name: 'script-local config wins',
    external: true,
    project: 'local',
    arrow: false,
  },
  {
    name: 'explicit project wins',
    external: true,
    project: 'explicit',
    arrow: false,
  },
  {
    name: 'compiler options remain effective',
    external: true,
    options: true,
    arrow: false,
  },
  {
    name: 'invalid local project stays an error',
    external: true,
    project: 'invalid',
    error: 'TS5109',
  },
  {
    name: 'explicit missing project stays an error',
    external: true,
    project: 'missing',
    error: 'TS5083',
  },
  {
    name: 'skip project remains explicit',
    external: true,
    skip: true,
    error: 'TS5109',
  },
  {
    name: 'working directory changes preserve config lookup',
    external: true,
    nested: true,
    workdir: true,
  },
  {
    name: 'TypeScript failure preserves exit status',
    external: true,
    exit: 17,
  },
];

async function fixture(t, scenario) {
  const directory = await fs.realpath(
    await fs.mkdtemp(path.join(os.tmpdir(), 'ql-typescript-')),
  );
  t.after(() => fs.rm(directory, { recursive: true, force: true }));
  const root = path.join(directory, 'panel');
  const repository = path.resolve(__dirname, '../..');
  await fs.mkdir(root);
  await fs.cp(path.join(repository, 'shell'), path.join(root, 'shell'), {
    recursive: true,
  });
  await fs.cp(path.join(repository, 'sample'), path.join(root, 'sample'), {
    recursive: true,
  });
  await fs.copyFile(
    path.join(repository, 'tsconfig.json'),
    path.join(root, 'tsconfig.json'),
  );
  const data = scenario.external
    ? path.join(directory, "external 中文 ' data")
    : path.join(root, 'data');
  for (const name of ['config', 'scripts', 'log', 'deps'])
    await fs.mkdir(path.join(data, name), { recursive: true });
  for (const name of [
    'config.sh',
    'task_before.sh',
    'task_before.js',
    'task_before.py',
    'task_after.sh',
    'crontab.list',
  ])
    await fs.writeFile(path.join(data, 'config', name), '');
  await fs.writeFile(path.join(root, 'shell/preload/env.sh'), '');
  await fs.writeFile(path.join(root, 'shell/preload/env.js'), '');
  const scriptDirectory = path.join(
    data,
    'scripts',
    scenario.nested ? 'repo 子目录' : '',
  );
  await fs.mkdir(scriptDirectory, { recursive: true });
  let script = path.join(scriptDirectory, 'probe.ts');
  const contents = `const answer: () => number = () => 42; console.log('TS_RESULT:' + answer() + ':' + answer.toString().includes('=>')); process.exit(${
    scenario.exit || 0
  });\n`;
  if (scenario.symlink) {
    const target = path.join(directory, 'linked-script.ts');
    await fs.writeFile(target, contents);
    await fs.symlink(target, script);
  } else await fs.writeFile(script, contents);
  const env = { ...process.env };
  for (const name of Object.keys(env))
    if (
      name.startsWith('TS_NODE_') ||
      name.startsWith('QL_') ||
      ['NODE_OPTIONS', 'NODE_PATH', 'work_dir', 'ID'].includes(name)
    )
      delete env[name];
  const bin = path.join(directory, 'bin');
  await fs.mkdir(bin);
  let interpreter;
  try {
    interpreter = require.resolve('ts-node/dist/bin-transpile.js');
  } catch {
    interpreter = execFileSync(
      'sh',
      ['-c', 'command -v ts-node-transpile-only'],
      { encoding: 'utf8' },
    ).trim();
  }
  await fs.symlink(interpreter, path.join(bin, 'ts-node-transpile-only'));
  await fs.writeFile(path.join(bin, 'pnpm'), '#!/bin/sh\nexit 0\n', {
    mode: 0o755,
  });
  Object.assign(env, {
    PATH:
      bin +
      path.delimiter +
      path.dirname(process.execPath) +
      path.delimiter +
      process.env.PATH,
    HOME: directory,
    QL_DIR: root,
    QL_DATA_DIR: data,
    QL_TRIGGER_ID: 'typescript-regression',
    real_time: 'true',
    no_delay: 'true',
  });
  const project = {
    compilerOptions: {
      module: 'CommonJS',
      moduleResolution: 'Node',
      target: 'ES5',
    },
  };
  if (scenario.project === 'local' || scenario.project === 'invalid') {
    if (scenario.project === 'invalid')
      project.compilerOptions.module = 'NodeNext';
    await fs.writeFile(
      path.join(scriptDirectory, 'tsconfig.json'),
      JSON.stringify(project),
    );
  }
  if (scenario.project === 'explicit') {
    env.TS_NODE_PROJECT = path.join(directory, 'custom project.json');
    await fs.writeFile(env.TS_NODE_PROJECT, JSON.stringify(project));
  }
  if (scenario.project === 'missing')
    env.TS_NODE_PROJECT = path.join(directory, 'missing.json');
  if (scenario.options)
    env.TS_NODE_COMPILER_OPTIONS = JSON.stringify({ target: 'ES5' });
  if (scenario.skip) env.TS_NODE_SKIP_PROJECT = 'true';
  if (scenario.workdir) env.work_dir = scriptDirectory;
  if (scenario.interpreterCwd) env.TS_NODE_CWD = scenario.interpreterCwd;
  return {
    root,
    data,
    env,
    cwd: directory,
    argv: [path.relative(path.join(data, 'scripts'), script)],
  };
}
module.exports = { fixture, scenarios };
