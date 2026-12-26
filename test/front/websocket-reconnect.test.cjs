const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const ts = require('typescript');
const vm = require('node:vm');

function fixture() {
  const sockets = [];
  const timers = new Set();
  const beats = new Set();
  class Socket {
    static OPEN = 1;
    readyState = 0;
    constructor(url) {
      this.url = url;
      sockets.push(this);
    }
    close() {
      this.onclose();
    }
  }
  const schedule = (set) => (fn) => {
    set.add(fn);
    return fn;
  };
  const source = fs.readFileSync(
    path.join(__dirname, '../../src/utils/websocket.ts'),
    'utf8',
  );
  const compiled = ts.transpileModule(source, {
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      target: ts.ScriptTarget.ES2020,
      esModuleInterop: true,
    },
  });
  const exports = {};
  vm.runInNewContext(compiled.outputText, {
    exports,
    URL,
    WebSocket: Socket,
    window: { location: { href: 'https://panel.invalid/' } },
    require: () => ({}),
    setTimeout: schedule(timers),
    clearTimeout: (id) => timers.delete(id),
    setInterval: schedule(beats),
    clearInterval: (id) => beats.delete(id),
  });
  const manager = exports.default.getInstance('/api/ws?token=fixture', {
    maxReconnectAttempts: 2,
  });
  function tick() {
    assert.equal(timers.size, 1);
    const [callback] = timers;
    timers.delete(callback);
    callback();
    return sockets.at(-1);
  }
  return { manager, sockets, timers, beats, tick };
}

test('successful connections reset the reconnect budget and keep subscriptions', () => {
  const { manager, sockets, timers, beats, tick } = fixture();
  let received = 0;
  manager.subscribe('runSubscriptionEnd', () => received++);
  let current = sockets[0];
  assert.equal(
    current.url,
    'wss://panel.invalid/api/ws/websocket?token=fixture',
  );
  for (let i = 0; i < 8; i++) {
    current.onopen();
    assert.equal(beats.size, 1);
    current.onmessage({ data: JSON.stringify({ type: 'runSubscriptionEnd' }) });
    current.close();
    assert.equal(beats.size, 0);
    current = tick();
  }
  assert.equal(received, 8);
  current.close();
  manager.close();
  assert.equal(timers.size, 0);
  assert.equal(beats.size, 0);
});

test('consecutive failures still stop and stale events cannot replenish the budget', () => {
  const { sockets, timers, beats, tick } = fixture();
  const first = sockets[0];
  first.close();
  tick().close();
  const last = tick();
  first.onopen();
  first.onclose();
  last.close();
  assert.equal(sockets.length, 3);
  assert.equal(timers.size, 0);
  assert.equal(beats.size, 0);
});
