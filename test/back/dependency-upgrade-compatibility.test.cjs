const assert = require('node:assert/strict');
const test = require('node:test');
const http = require('node:http');
const { once } = require('node:events');
const spawn = require('cross-spawn');
const sockjs = require('sockjs');

test('cross-spawn preserves literal arguments without invoking a shell', () => {
  const args = ['two words', '中文', 'a"b', 'a\\"b', '$(echo unexpected)'];
  const result = spawn.sync(
    process.execPath,
    [
      '-e',
      'process.stdout.write(JSON.stringify(process.argv.slice(1)))',
      ...args,
    ],
    { encoding: 'utf8' },
  );
  assert.ifError(result.error);
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(JSON.parse(result.stdout), args);
});

test(
  'SockJS exchanges messages through the upgraded WebSocket driver',
  { timeout: 10000 },
  async (t) => {
    const server = http.createServer();
    const connections = new Set();
    const service = sockjs.createServer({ log() {} });
    service.on('connection', (connection) => {
      connections.add(connection);
      connection.on('data', (message) => connection.write(`echo:${message}`));
      connection.on('close', () => connections.delete(connection));
    });
    service.installHandlers(server, { prefix: '/echo' });
    t.after(async () => {
      for (const connection of connections) connection.close();
      await new Promise((resolve) => server.close(resolve));
    });
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    const socket = new WebSocket(
      `ws://127.0.0.1:${server.address().port}/echo/000/session/websocket`,
    );
    t.after(() => socket.close());
    await new Promise((resolve, reject) => {
      socket.onerror = () => reject(new Error('WebSocket connection failed'));
      socket.onmessage = ({ data }) => {
        if (data === 'o') socket.send(JSON.stringify(['hello 中文']));
        else if (data.startsWith('a')) {
          try {
            assert.deepEqual(JSON.parse(data.slice(1)), ['echo:hello 中文']);
            resolve();
          } catch (error) {
            reject(error);
          }
        }
      };
    });
    const closed = once(socket, 'close');
    socket.close();
    await closed;
  },
);
