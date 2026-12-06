const test = require('node:test');
const assert = require('node:assert/strict');
const http = require('node:http');
const express = require('express');
const {
  sendCronLog,
  readCronLogResponse,
} = require('../../back/shared/logResponse');

async function fixture(t, content, settings = {}) {
  const result = {
    content,
    status: 'completed',
    logPath: '路径/"run.log',
    triggerId: 'trigger',
    offset: 0,
    nextOffset: Buffer.byteLength(content),
    total: Buffer.byteLength(content),
    truncated: false,
  };
  const body = {
    code: 200,
    data: Buffer.isBuffer(content) ? content.toString('utf8') : content,
    logStatus: result.status,
    logPath: result.logPath,
    triggerId: result.triggerId,
    cursor: result.cursor,
    reset: result.reset,
    offset: result.offset,
    nextOffset: result.nextOffset,
    total: result.total,
    truncated: result.truncated,
  };
  const app = express();
  for (const [key, value] of Object.entries(settings)) app.set(key, value);
  app.get('/reference', (_req, res) => res.send(body));
  app.get('/optimized', (_req, res, next) =>
    readCronLogResponse(res, async () => result).catch(next),
  );
  const server = await new Promise((resolve) => {
    const s = app.listen(0, '127.0.0.1', () => resolve(s));
  });
  t.after(
    () =>
      new Promise((resolve) => {
        server.close(resolve);
        server.closeAllConnections();
      }),
  );
  const request = (path, options = {}) =>
    new Promise((resolve, reject) => {
      const req = http.request(
        { host: '127.0.0.1', port: server.address().port, path, ...options },
        (res) => {
          const chunks = [];
          res.on('data', (b) => chunks.push(b));
          res.on('end', () =>
            resolve({
              status: res.statusCode,
              headers: res.headers,
              body: Buffer.concat(chunks),
            }),
          );
        },
      );
      req.on('error', reject);
      req.end();
    });
  return { request, result };
}

test('cached large log JSON preserves bytes, Unicode, HEAD and conditional responses', async (t) => {
  const content =
    'a'.repeat(32767) +
    '🚀' +
    '\u0000\b\n\r\t"\\<>&\u2028\u2029中文\ud800x\udc00'.repeat(12000);
  const { request, result } = await fixture(t, content);
  const reference = await request('/reference');
  const rows = await Promise.all(
    Array.from({ length: 16 }, () => request('/optimized')),
  );
  for (const response of rows) {
    assert.deepEqual(response.body, reference.body);
    assert.equal(JSON.parse(response.body).data, result.content);
    for (const key of ['content-type', 'content-length', 'etag'])
      assert.equal(response.headers[key], reference.headers[key]);
  }
  const head = await request('/optimized', { method: 'HEAD' });
  assert.equal(head.body.length, 0);
  assert.equal(
    head.headers['content-length'],
    reference.headers['content-length'],
  );
  const fresh = await request('/optimized', {
    headers: { 'If-None-Match': reference.headers.etag },
  });
  assert.equal(fresh.status, 304);
  assert.equal(fresh.body.length, 0);
});

test('small logs and configured JSON formatting retain Express semantics', async (t) => {
  for (const [content, settings] of [
    ['运行中...\n', {}],
    ['中文<>&"'.repeat(20000), { 'json escape': true }],
    ['x'.repeat(70000), { 'json spaces': 2 }],
    [
      'x'.repeat(70000),
      {
        'json replacer': (key, value) =>
          key === 'logPath' ? undefined : value,
      },
    ],
    ['x'.repeat(70000), { etag: false }],
  ]) {
    await t.test(JSON.stringify(Object.keys(settings)), async (t) => {
      const { request } = await fixture(t, content, settings);
      const a = await request('/reference'),
        b = await request('/optimized');
      assert.deepEqual(b.body, a.body);
      for (const k of ['content-type', 'content-length', 'etag'])
        assert.equal(b.headers[k], a.headers[k]);
    });
  }
});

test('encoding reuse compares current text and every response field, expires and stays bounded', async () => {
  const app = {
    get() {
      return undefined;
    },
  };
  const send = (result, owner = app) => {
    const headers = new Map();
    return sendCronLog(
      {
        app: owner,
        get: (k) => headers.get(k),
        set(k, v) {
          headers.set(k, v);
        },
        send: (body) => body,
      },
      result,
    );
  };
  const result = {
    content: 'A'.repeat(70000),
    status: 'completed',
    offset: 0,
    nextOffset: 70000,
    total: 70000,
    truncated: false,
  };
  const first = send(result);
  assert.ok(Buffer.isBuffer(first));
  const second = send({ ...result });
  assert.notEqual(
    second,
    first,
    'a one-off response must not retain its encoding',
  );
  assert.equal(
    send({ ...result }),
    second,
    'a repeated response admits only freshly encoded current text',
  );
  const changed = send({ ...result, content: 'B'.repeat(70000) });
  assert.notEqual(changed, first);
  assert.equal(JSON.parse(changed).data, 'B'.repeat(70000));
  const rewritten = send({ ...result, content: 'B'.repeat(70000) });
  assert.notEqual(
    rewritten,
    changed,
    'a rewrite returns to admission without retaining the changed first response',
  );
  assert.equal(send({ ...result, content: 'B'.repeat(70000) }), rewritten);
  for (let i = 0; i < 8; i++)
    send({ ...result, logPath: `different-${i}.log` });
  const last = send(result),
    repeated = send(result);
  assert.notEqual(
    repeated,
    last,
    'distinct tasks cannot prime a large entry for another task',
  );
  assert.equal(send(result), repeated);
  for (const patch of [
    { status: 'running' },
    { logPath: 'new.log' },
    { triggerId: 'new' },
    { cursor: '0.digest' },
    { reset: true },
    { offset: 1 },
    { nextOffset: 69999 },
    { total: 70001 },
    { truncated: true },
  ]) {
    const a = send(result),
      b = send({ ...result, ...patch });
    assert.notEqual(a, b);
    for (const [key, value] of Object.entries(patch))
      assert.equal(JSON.parse(b)[key === 'status' ? 'logStatus' : key], value);
  }
  const before = send(result);
  assert.notEqual(
    send(result, {
      get() {
        return undefined;
      },
    }),
    before,
    'applications cannot share an entry',
  );
  send(result);
  const fresh = send(result);
  await new Promise((resolve) => setTimeout(resolve, 1100));
  assert.notEqual(send(result), fresh, 'idle expiry releases the cached entry');
  const escaped = { ...result, content: '\u0000'.repeat(800000) };
  assert.notEqual(
    send(escaped),
    send(escaped),
    'encoded bytes count toward the retention budget',
  );
  assert.equal(JSON.parse(send(escaped)).data, escaped.content);
});

test('log read allocation is bounded and disconnects or read errors cannot leak slots', async () => {
  const { EventEmitter } = require('node:events');
  const response = () => {
    const res = new EventEmitter();
    res.destroyed = false;
    res.sent = [];
    res.send = (body) => res.sent.push(body);
    return res;
  };
  const rows = [];
  let active = 0,
    peak = 0;
  const start = (index) => {
    const res = response();
    const row = { res, entered: false, finish: undefined };
    rows[index] = row;
    row.promise = readCronLogResponse(res, async () => {
      row.entered = true;
      active++;
      peak = Math.max(peak, active);
      try {
        await new Promise((resolve, reject) => {
          row.finish = (error) => (error ? reject(error) : resolve());
        });
        return {
          content: String(index),
          status: 'completed',
          offset: 0,
          nextOffset: 1,
          total: 1,
          truncated: false,
        };
      } finally {
        active--;
      }
    });
    return row;
  };
  for (let i = 0; i < 6; i++) start(i);
  const turn = () => new Promise((resolve) => setImmediate(resolve));
  await turn();
  assert.deepEqual(
    rows.map((x) => x.entered),
    [true, true, false, false, false, false],
  );
  rows[2].res.destroyed = true;
  rows[2].res.emit('close');
  await rows[2].promise;
  assert.equal(rows[2].res.listenerCount('close'), 0);
  rows[0].res.destroyed = true;
  rows[0].res.emit('close');
  await turn();
  assert.equal(
    rows[3].entered,
    false,
    'disconnect does not release an unfinished read',
  );
  rows[0].finish();
  await rows[0].promise;
  await turn();
  assert.equal(rows[3].entered, true);
  assert.deepEqual(rows[0].res.sent, []);
  const failed = assert.rejects(rows[1].promise, /read failed/);
  rows[1].finish(new Error('read failed'));
  await failed;
  await turn();
  assert.equal(rows[4].entered, true);
  rows[3].finish();
  rows[4].finish();
  await Promise.all([rows[3].promise, rows[4].promise]);
  await turn();
  assert.equal(rows[5].entered, true);
  rows[5].finish();
  await rows[5].promise;
  assert.equal(peak, 2);
  assert.equal(active, 0);
  for (const row of rows) assert.equal(row.res.listenerCount('close'), 0);
  const closed = response();
  closed.destroyed = true;
  await readCronLogResponse(closed, async () => {
    assert.fail('closed viewer must not read');
  });
  const throwing = response();
  throwing.send = () => {
    throw new Error('send failed');
  };
  await assert.rejects(
    readCronLogResponse(throwing, async () => ({ content: 'x' })),
    /send failed/,
  );
  const last = response();
  await readCronLogResponse(last, async () => ({ content: 'x' }));
  assert.equal(last.sent.length, 1);
});

test('byte JSON encoding preserves split and invalid UTF-8, escaping, HEAD and ETag', async (t) => {
  const content = Buffer.concat([
    Buffer.from('a'.repeat(8191) + '🚀中文\u2028\u2029'),
    Buffer.from(Array.from({ length: 256 * 300 }, (_, i) => i % 256)),
    Buffer.from('\u0000\b\n\r\t"\\<>&'.repeat(3000)),
    Buffer.from([0xf0, 0x9f]),
  ]);
  const { request } = await fixture(t, content);
  const reference = await request('/reference');
  for (let i = 0; i < 4; i++) {
    const result = await request('/optimized');
    assert.deepEqual(result.body, reference.body);
    assert.equal(JSON.parse(result.body).data, content.toString('utf8'));
    for (const name of ['content-type', 'content-length', 'etag'])
      assert.equal(result.headers[name], reference.headers[name]);
  }
  const head = await request('/optimized', { method: 'HEAD' });
  assert.equal(head.body.length, 0);
  assert.equal(
    head.headers['content-length'],
    reference.headers['content-length'],
  );
  const cached = await request('/optimized', {
    headers: { 'If-None-Match': reference.headers.etag },
  });
  assert.equal(cached.status, 304);
  assert.equal(cached.body.length, 0);
});

test('byte responses retain small-log and custom Express JSON settings', async (t) => {
  for (const [content, settings] of [
    [Buffer.from('小日志🚀'), {}],
    [Buffer.from('中文<>&"'.repeat(20000)), { 'json escape': true }],
    [Buffer.alloc(70000, 65), { 'json spaces': 2 }],
    [
      Buffer.alloc(70000, 65),
      {
        'json replacer': (key, value) =>
          key === 'logPath' ? undefined : value,
      },
    ],
  ]) {
    const { request } = await fixture(t, content, settings);
    const reference = await request('/reference');
    const result = await request('/optimized');
    assert.deepEqual(result.body, reference.body);
    for (const name of ['content-type', 'content-length', 'etag'])
      assert.equal(result.headers[name], reference.headers[name]);
  }
});

test('byte encoding reuse compares copied current bytes and counts expanded JSON in its budget', () => {
  const app = { get: () => undefined };
  const send = (content) => {
    const headers = new Map();
    return sendCronLog(
      {
        app,
        get: (k) => headers.get(k),
        set: (k, v) => headers.set(k, v),
        send: (body) => body,
      },
      {
        content,
        status: 'completed',
        offset: 0,
        nextOffset: content.length,
        total: content.length,
        truncated: false,
      },
    );
  };
  const parent = Buffer.alloc(8 * 1024 * 1024, 65);
  const content = parent.subarray(1024, 71024);
  const first = send(content),
    admitted = send(content);
  assert.notEqual(first, admitted);
  assert.equal(send(Buffer.from(content)), admitted);
  content[0] = 66;
  const changed = send(content);
  assert.notEqual(changed, admitted);
  assert.equal(JSON.parse(changed).data, content.toString('utf8'));
  const next = send(content);
  assert.notEqual(next, changed);
  assert.equal(send(Buffer.from(content)), next);
  const escaped = Buffer.alloc(800000);
  assert.notEqual(send(escaped), send(escaped));
  assert.equal(JSON.parse(send(escaped)).data, escaped.toString('utf8'));
});
