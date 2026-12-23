const test = require('node:test');
const assert = require('node:assert/strict');
const { Sequelize } = require('sequelize');
const load = require('../helpers/load-security-module.cjs');
const { installTriggerHistory } = require('../../back/cron/history');

test('saved views match whole labels with In and Nin', async (t) => {
  const db = new Sequelize({
    dialect: 'sqlite',
    storage: ':memory:',
    logging: false,
  });
  t.after(() => db.close());
  const models = load('back/data/cron.ts', { '.': { sequelize: db } });
  load('back/data/runningInstance.ts', { '.': { sequelize: db } });
  load('back/data/cronStats.ts', { '.': { sequelize: db } });
  await db.sync();
  await db.transaction((transaction) => installTriggerHistory(db, transaction));
  const Service = load('back/services/cron.ts', {
    '../data/cron': models,
    '../config': {},
    '../schedule/client': {},
    '../config/util': { safeJSONParse: (value) => JSON.parse(value || '{}') },
    '../cron/execution/cronLimit': {},
    '../shared/logStreamManager': {},
    '../shared/utils': {},
    '../data/runningInstance': {},
    '../shared/i18n': { t: (key) => key },
  }).default;
  const service = new Service({ info() {}, error() {}, warn() {} });

  const rows = {
    one: ['已封号'],
    two: ['已封号', '工具'],
    similar: ['未已封号', 'VIP'],
    special: ['a"b', '50%', 'vip', "it's :labels0 ? $1"],
    escaped: ['prefix"目标'],
    text: '已封号',
    empty: [],
    none: null,
  };
  for (const [name, labels] of Object.entries(rows)) {
    await models.CrontabModel.create({ name, command: 'task a.sh', labels });
  }
  const names = async (filters, filterRelation) => {
    const { data, total } = await service.crontabs(
      { queryString: JSON.stringify({ filters, filterRelation }) },
      true,
    );
    assert.equal(total, data.length);
    return data.map(({ name }) => name).sort();
  };
  const all = Object.keys(rows).sort();
  for (const [value, expected] of [
    [['已封号'], ['one', 'two']],
    ['已封号', ['one', 'two']],
    [[['已封号']], ['one', 'two']],
    [
      ['工具', 'VIP'],
      ['similar', 'two'],
    ],
    [['a"b'], ['special']],
    [['50%'], ['special']],
    [['%'], []],
    [["it's :labels0 ? $1"], ['special']],
    [['目标'], []],
    [['prefix"目标'], ['escaped']],
    [[], []],
  ]) {
    const filter = (operation) => [{ property: 'labels', operation, value }];
    assert.deepEqual(await names(filter('In')), expected);
    assert.deepEqual(
      await names(filter('Nin')),
      all.filter((name) => !expected.includes(name)),
    );
  }

  const filters = [
    { property: 'labels', operation: 'In', value: ['已封号'] },
    { property: 'labels', operation: 'Nin', value: ['工具'] },
  ];
  assert.deepEqual(await names(filters), ['one']);
  assert.deepEqual(await names(filters, 'or'), all);

  const composed = (operation, value) => [
    { property: 'labels', operation, value },
    { property: 'name', operation: 'In', value: ['one'] },
  ];
  for (const [operation, value, and, or] of [
    ['In', [], [], ['one']],
    ['Nin', [], ['one'], all],
    ['In', ['工具'], [], ['one', 'two']],
    ['Nin', ['已封号'], [], all.filter((name) => name !== 'two')],
  ]) {
    assert.deepEqual(await names(composed(operation, value)), and);
    assert.deepEqual(await names(composed(operation, value), 'or'), or);
  }

  await db.query(
    `INSERT INTO Crontabs (name, command, labels, createdAt, updatedAt)
     VALUES ('malformed', 'task a.sh', '["已封号"', 0, 0)`,
  );
  assert.deepEqual(await names([filters[0]]), ['one', 'two']);
});
