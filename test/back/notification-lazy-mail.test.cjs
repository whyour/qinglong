const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const Module = require('node:module');
const load = require('../helpers/load-security-module.cjs');

test('mail dependencies load only for email while preserving recipients, content and audit', async () => {
  const original = Module._load;
  let imports = 0;
  let closed = 0;
  const messages = [],
    audit = [];
  Module._load = function (name, ...args) {
    if (name !== 'nodemailer') return original.call(this, name, ...args);
    imports++;
    return {
      createTransport: (options) => ({
        sendMail: async (message) => {
          messages.push({ options, message });
          return { messageId: 'test' };
        },
        close: () => closed++,
      }),
    };
  };
  try {
    const NotificationService = load(path.resolve('back/services/notify.ts'), {
      typedi: { Service: () => (x) => x },
      '../config/util': {},
      '../shared/i18n': { t: (x) => x },
      '../data/notificationSettings': {
        readNotificationMode: async () => ({}),
      },
      '../shared/notificationAudit': {
        persistNotificationAudit: async (x) => audit.push(x),
      },
      '../config/http': { httpClient: { post: async () => ({ code: 0 }) } },
    }).default;
    const service = new NotificationService();
    assert.equal(imports, 0);
    await service.testNotify(
      { type: 'wpush', wpushApiKey: 'test' },
      'other',
      'channel',
    );
    assert.equal(imports, 0);
    assert.equal(
      await service.testNotify(
        {
          type: 'email',
          emailService: 'test',
          emailUser: 'sender@example.com',
          emailPass: 'fake',
          emailTo: 'one@example.com；two@example.com',
        },
        'subject',
        'line1\nline2',
      ),
      true,
    );
    assert.equal(imports, 1);
    assert.equal(closed, 1);
    assert.deepEqual(messages[0].message.to, [
      'one@example.com',
      'two@example.com',
    ]);
    assert.equal(messages[0].message.subject, 'subject');
    assert.equal(messages[0].message.html, 'line1<br/>line2');
    assert.equal(audit.at(-1).status, 0);
  } finally {
    Module._load = original;
  }
});
