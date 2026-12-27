const test = require('node:test');
const assert = require('node:assert/strict');
const http = require('node:http');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { once } = require('node:events');

test('standalone task API uses local routes, converts results and rejects malformed IDs', async (t) => {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), 'ql-api-'));
  const key = process.env.QL_RUST_BASE;
  process.env.QL_RUST_BASE = base;
  const app = http.createServer();
  t.after(async () => {
    if (key === undefined) delete process.env.QL_RUST_BASE;
    else process.env.QL_RUST_BASE = key;
    if (app.listening) await new Promise((resolve) => app.close(resolve));
    fs.rmSync(base, { recursive: true, force: true });
  });
  fs.mkdirSync(path.join(base, '.qlapi'));
  const messages = [];
  app.on('request', async (req, res) => {
    let raw = '';
    for await (const chunk of req) raw += chunk;
    messages.push([
      req.method,
      req.url,
      raw && JSON.parse(raw),
      req.headers.authorization,
    ]);
    const row = {
      id: 7,
      name: 'fixture',
      position: 10,
      command: 'true',
      schedule: '0 8 * * *',
      extra_schedules: [{ schedule: '0 1 * * *' }],
      last_execution_time: 12,
    };
    const data = req.url.startsWith('/api/crons?')
      ? { data: [row], total: 1 }
      : req.url.startsWith('/api/envs?')
      ? [row]
      : row;
    res.end(JSON.stringify({ code: 200, data }));
  });
  app.listen(path.join(base, '.qlapi/api.sock'));
  await once(app, 'listening');
  const api = require('../../shell/preload/script-api.cjs');
  assert.equal((await api('getEnvById', { id: '../system' })).code, 400);
  assert.equal((await api('runCrons', { ids: [] })).code, 400);
  await assert.rejects(api('unknown'));
  assert.equal(messages.length, 0);
  const result = await api('getEnvs', { searchValue: 'a&b' });
  assert.equal(result.data[0].position, '10');
  assert.deepEqual(messages[0], [
    'GET',
    '/api/envs?searchValue=a%26b',
    '',
    undefined,
  ]);
  const tasks = await api('getCrons');
  assert.equal(tasks.data[0].last_execution_time, '12');
  await api('updateCron', { id: 7, name: 'updated' });
  const body = messages.at(-1)[2];
  assert.equal(body.name, 'updated');
  assert.equal(body.command, 'true');
  assert.deepEqual(body.extra_schedules, [{ schedule: '0 1 * * *' }]);
  await api('systemNotify', {
    title: 'test',
    content: 'ok',
    notificationInfo: { type: 17 },
  });
  assert.equal(messages.at(-1)[2].notificationInfo.type, 'webhook');
  await api('recordNotifyLog', { success: true });
  assert.equal(messages.at(-1)[1], '/script/audit');
});
