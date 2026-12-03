const assert = require('node:assert/strict');
const test = require('node:test');
const vm = require('node:vm');
const { execFileSync } = require('node:child_process');
const { Sequelize } = require('sequelize');
const load = require('../helpers/load-security-module.cjs');

const connectionValues = {
  QL_URL: 'https://panel.example.invalid',
  QL_ACCESS_TOKEN: 'synthetic-token',
  QL_CLIENT_ID: 'synthetic-client',
  QL_CLIENT_SECRET: 'literal \'"` ${value} \\ secret',
};
const reservedNames = [
  'QL_DIR',
  'ql_data_dir',
  'QlPort',
  'QL_CLI_CONFIG',
  'QL_CLI_PRELOAD_ARGS',
  'QL_TRIGGER_ID',
  'QL_SCRIPT_START_FILE',
  'QL_URL_OPTIONS',
  'QL_CUSTOM',
  'NODE_OPTIONS',
];

async function fixture(t) {
  const sequelize = new Sequelize('sqlite::memory:', { logging: false });
  t.after(() => sequelize.close());
  const output = {};
  const EnvService = load('back/services/env.ts', {
    typedi: { Service: () => (x) => x, Inject: () => () => {} },
    '../data': { sequelize },
    '../config': { envFile: 'sh', jsEnvFile: 'js', pyEnvFile: 'py' },
    '../shared/i18n': { t: (text) => text },
    '../shared/utils': {
      writeFileWithLock: async (file, text) => {
        output[file] = text;
      },
    },
  }).default;
  await sequelize.sync();
  return {
    service: new EnvService({ warn() {} }),
    model: sequelize.models.Env,
    output,
  };
}

test('task environment allows client connection names while retaining reserved namespaces', () => {
  const { isAllowedTaskEnvName } = load('back/shared/taskEnvName.ts', {
    './i18n': { t: (text) => text },
  });
  for (const name of Object.keys(connectionValues)) {
    assert.equal(isAllowedTaskEnvName(name), true, name);
    assert.equal(isAllowedTaskEnvName(name.toLowerCase()), true, name);
  }
  assert.equal(isAllowedTaskEnvName('Ql_Url'), true);
  assert.equal(isAllowedTaskEnvName('APP_URL'), true);
  for (const name of [
    ...reservedNames,
    'QL_URL\n',
    'QL_URL;command',
    '',
    undefined,
    123,
  ]) {
    assert.equal(isAllowedTaskEnvName(name), false, String(name));
  }
});

test('client connection variables support create, update, enable and rename', async (t) => {
  const { service } = await fixture(t);
  const created = await service.create(
    Object.entries(connectionValues).map(([name, value]) => ({ name, value })),
  );
  assert.equal(created.length, 4);
  for (const env of created) {
    const updated = await service.update({
      id: env.id,
      value: `updated-${env.name}`,
    });
    assert.equal(updated.name, env.name);
    assert.equal(updated.value, `updated-${env.name}`);
  }
  const ids = created.map((env) => env.id);
  await service.disabled(ids);
  assert.ok((await service.envs()).every((env) => env.status === 1));
  await service.enabled(ids);
  assert.ok(
    (await service.envs()).every(
      (env) => env.status === 0 && env.securityBlocked === false,
    ),
  );
  for (const env of created) {
    await service.updateNames({ ids: [env.id], name: 'APP_VALUE' });
    await service.updateNames({ ids: [env.id], name: env.name });
    assert.equal((await service.getDb({ id: env.id })).name, env.name);
  }
});

test('legacy client variables reach all task languages while runtime controls remain blocked', async (t) => {
  const { service, model, output } = await fixture(t);
  await model.bulkCreate([
    ...Object.entries(connectionValues).map(([name, value]) => ({
      name,
      value,
      status: 0,
    })),
    ...reservedNames.map((name) => ({ name, value: 'untrusted', status: 0 })),
  ]);
  const listed = await service.envs();
  for (const env of listed) {
    assert.equal(
      env.securityBlocked,
      reservedNames.includes(env.name),
      env.name,
    );
  }
  await service.set_envs();
  const context = { process: { env: {} } };
  vm.runInNewContext(output.js, context);
  assert.deepEqual(context.process.env, connectionValues);

  const names = Object.keys(connectionValues);
  const shellValues = execFileSync(
    '/bin/bash',
    [
      '-c',
      output.sh + '\nfor name; do printf "%s\\0" "${!name}"; done',
      'env-test',
      ...names,
    ],
    { encoding: 'utf8', env: {} },
  )
    .split('\0')
    .slice(0, -1);
  assert.deepEqual(shellValues, Object.values(connectionValues));
  const pythonValues = JSON.parse(
    execFileSync(
      'python3',
      [
        '-c',
        output.py +
          '\nprint(json.dumps({name: os.environ[name] for name in ' +
          JSON.stringify(names) +
          '}))',
      ],
      { encoding: 'utf8' },
    ),
  );
  assert.deepEqual(pythonValues, connectionValues);

  for (const name of reservedNames) {
    for (const text of Object.values(output)) {
      assert.equal(text.includes(name), false, name);
    }
    const env = listed.find((row) => row.name === name);
    await assert.rejects(service.enabled([env.id]), { status: 400 });
    await assert.rejects(service.create([{ name, value: 'new-value' }]), {
      status: 400,
    });
    await assert.rejects(service.updateNames({ ids: [listed[0].id], name }), {
      status: 400,
    });
  }
});
