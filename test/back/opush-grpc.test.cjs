const assert = require('node:assert/strict');
const path = require('node:path');
const test = require('node:test');
const load = require('../helpers/load-security-module.cjs');

const back = (file) => path.join(__dirname, '../../back', file);
const protocol = load(back('protos/api.ts'));
const constants = load(back('config/const.ts'), {
  './container': { maybeSudo: (x) => x },
});

test('Opush survives protobuf and JSON round trips without changing existing modes', () => {
  assert.equal(protocol.NotificationMode.opush, 23);
  for (let value = 0; value <= 23; value++) {
    const name = protocol.notificationModeToJSON(value);
    assert.equal(protocol.notificationModeFromJSON(name), value);
    assert.equal(constants.NotificationModeStringMap[value], name);
  }
  const request = protocol.SystemNotifyRequest.create({
    title: 'title',
    content: 'content',
    notificationInfo: {
      type: 23,
      opushKey: 'test-key',
      opushGroup: 'qinglong',
      opushLevel: 'timeSensitive',
      opushUrl: 'https://example.test',
    },
  });
  const decoded = protocol.SystemNotifyRequest.decode(
    protocol.SystemNotifyRequest.encode(request).finish(),
  );
  assert.deepEqual(decoded, request);
  assert.deepEqual(
    protocol.SystemNotifyRequest.fromJSON(
      protocol.SystemNotifyRequest.toJSON(request),
    ),
    request,
  );
});

test('decoded SystemNotify requests reach Opush with explicit or saved configuration', async () => {
  const calls = [];
  const decorators = { Service: () => (x) => x, Inject: () => () => {} };
  const NotificationService = load(back('services/notify.ts'), {
    typedi: decorators,
    '../data/notificationSettings': {
      readNotificationMode: async () => ({
        type: 'opush',
        opushKey: 'https://push.example.test/saved-key',
      }),
    },
    '../config/util': {},
    '../shared/i18n': { t: (x) => x },
    '../config/http': {
      httpClient: {
        post: async (url, options) => {
          calls.push({ url, body: options.json });
          return { code: 200, message: 'success' };
        },
      },
    },
  }).default;
  const SystemService = load(back('services/system.ts'), {
    typedi: decorators,
    '../config': {},
    '../config/const': constants,
    '../config/util': {},
    '../data/dependence': {},
    '../data/system': {
      AuthDataType: { notifyLog: 'notifyLog' },
      NotifyStatus: { success: 0, fail: 1 },
      SystemModel: { create: async () => {}, findAll: async () => [] },
    },
    '../cron/execution/cronLimit': {},
    '../schedule/client': {},
    '../shared/i18n': { t: (x) => x },
    './notify': {},
    './schedule': {},
    './sock': {},
  }).default;
  const notification = new NotificationService();
  const system = new SystemService({ error() {} });
  system.notificationService = notification;

  for (const info of [
    {
      type: 23,
      opushKey: 'explicit-key',
      opushGroup: 'qinglong',
      opushLevel: 'timeSensitive',
      opushUrl: 'https://example.test',
    },
    { type: 23, opushKey: 'explicit-key' },
    undefined,
  ]) {
    const decoded = protocol.SystemNotifyRequest.decode(
      protocol.SystemNotifyRequest.encode(
        protocol.SystemNotifyRequest.create({
          title: 'title',
          content: 'content',
          notificationInfo: info,
        }),
      ).finish(),
    );
    assert.equal((await system.notify(decoded)).code, 200);
    assert.deepEqual(calls.at(-1), {
      url: info
        ? 'https://opu.sh/explicit-key'
        : 'https://push.example.test/saved-key',
      body: {
        title: 'title',
        body: 'content',
        ...(info?.opushGroup
          ? {
              group: 'qinglong',
              level: 'timeSensitive',
              url: 'https://example.test',
            }
          : {}),
      },
    });
  }
});
