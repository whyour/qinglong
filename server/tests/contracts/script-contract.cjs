const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const path = require('node:path');
const { setTimeout: sleep } = require('node:timers/promises');
const SockJS = require('sockjs-client');

async function prepare(dir, root) {
  // Run the actual develop task wrapper in an isolated data directory.
  for (const name of ['scripts', 'log', 'bin', 'config', '.tmp'])
    await fs.mkdir(path.join(dir, name), { recursive: true });
  await fs.cp(path.join(root, 'shell'), path.join(dir, 'shell'), {
    recursive: true,
  });
  const task = path.join(dir, 'bin', 'task');
  await fs.symlink('../shell/task.sh', task);
  await fs.chmod(task, 0o700);
  return task;
}

async function until(fn, stage) {
  for (let i = 0; i < 160; i++) {
    if (await fn()) return;
    await sleep(50);
  }
  throw new Error('Timed out waiting for ' + stage);
}

async function listen(t, port, token, transport) {
  const ws = new SockJS(
    'http://127.0.0.1:' + port + '/panel/api/ws?token=' + token,
    null,
    { transports: [transport] },
  );
  const events = [];
  t.after(() => ws.close());
  ws.onmessage = ({ data }) => events.push(JSON.parse(data));
  await until(() => ws.readyState === SockJS.OPEN, 'socket open');
  // Confirm the asynchronous listener is ready before starting the task.
  let last = 0;
  await until(() => {
    if (events.some((e) => e.type === 'heartbeat')) return true;
    if (Date.now() - last > 150) {
      ws.send(JSON.stringify({ type: 'heartbeat' }));
      last = Date.now();
    }
    return false;
  }, 'socket registration');
  const read = () =>
    events
      .filter((e) => e.type === 'manuallyRunScript')
      .map((e) => e.message)
      .join('');
  ws.onclose = (event) => {
    read.closed = { code: event.code };
  };
  return read;
}

async function exercise(
  t,
  { addresses, request, token, auth, save, dir, nativeResponses, sign },
) {
  const { shareStore } = require('../../../back/shared/store');
  const root = path.join(dir, 'scripts');
  const file = (name) => path.join(root, name);
  const ports = [addresses.node, addresses.native];
  const call = (port, url, method = 'GET', body, headers = auth) =>
    request(
      port,
      url,
      method,
      body === undefined
        ? headers
        : { ...headers, 'content-type': 'application/json' },
      body === undefined ? undefined : JSON.stringify(body),
    );
  const compare = async (url, method = 'GET', body, headers = auth) => {
    const [node, native] = await Promise.all(
      ports.map((port) => call(port, url, method, body, headers)),
    );
    assert.deepEqual(
      native,
      node,
      url +
        ' ' +
        method +
        ' ' +
        native.body.slice(0, 180) +
        ' vs ' +
        node.body.slice(0, 180),
    );
    return native;
  };
  const success = async (url, method = 'GET', body) => {
    const result = await compare(url, method, body);
    const key =
      method +
      ' ' +
      url
        .split('?')[0]
        .replace(/^\/panel/, '')
        .replace(/\/$/, '');
    const data = JSON.parse(result.body);
    assert.equal(data.code, 200);
    nativeResponses.confirm(key, result);
    return data;
  };
  await save({ tokens: { desktop: [{ value: token }] } });
  await fs.mkdir(file('folder'));
  await fs.mkdir(file('.git'));
  await fs.mkdir(file('node_modules'));
  await fs.writeFile(file('folder/sample.sh'), 'echo 青龙\n');
  await fs.writeFile(file('token.json'), 'script file');
  await fs.writeFile(file('.git/hidden'), 'excluded');
  await fs.symlink(path.join(dir, 'config'), file('link'));
  await fs.writeFile(path.join(dir, 'config', 'private.txt'), 'fixture-only');

  await t.test(
    'Script tree, detail, HEAD and retired endpoint match develop',
    async () => {
      const tree = (await success('/api/scripts')).data;
      assert.deepEqual(
        tree.map((e) => e.title),
        ['folder', 'token.json'],
      );
      assert.equal(tree[0].children[0].key, 'folder/sample.sh');
      assert.equal(
        (await success('/panel/api/scripts/?path=folder')).data[0].title,
        'sample.sh',
      );
      assert.equal(
        (await success('/api/scripts/detail?path=folder&file=sample.sh')).data,
        'echo 青龙\n',
      );
      assert.equal(
        (await success('/api/scripts/detail?file=token.json')).data,
        'script file',
      );
      assert.equal(
        (await compare('/api/scripts/detail?file=token.json', 'HEAD')).status,
        200,
      );
      assert.equal((await compare('/api/scripts/detail')).status, 400);
      const retired = await compare('/api/scripts/old.sh');
      assert.equal(JSON.parse(retired.body).code, 410);
      nativeResponses.record('GET /api/scripts/:file', retired);
      for (const name of [
        'absent',
        'link/private.txt',
        '../config/private.txt',
      ]) {
        assert.equal(
          JSON.parse(
            (
              await compare(
                '/api/scripts/detail?file=' + encodeURIComponent(name),
              )
            ).body,
          ).data,
          '',
        );
      }
    },
  );

  await t.test(
    'Script browser paginates and invalidates directory versions after a write',
    async () => {
      for (let n = 0; n < 52; n++)
        await fs.writeFile(
          file('item-' + String(n).padStart(3, '0') + '.js'),
          '',
        );
      const first = await success('/api/scripts/entries');
      assert.equal(first.data.length, 50);
      assert.equal(first.data[0].title, 'folder');
      assert.ok(first.next);
      const second = await success(
        '/api/scripts/entries?after=' + encodeURIComponent(first.next),
      );
      assert.equal(second.data.length, 4);
      assert.equal(second.next, null);
      assert.equal(
        (await success('/api/scripts/entries?folders=true')).data.length,
        1,
      );
      assert.equal(
        (await success('/api/scripts/entries?path=folder')).data[0].title,
        'sample.sh',
      );
      const search = await success('/api/scripts/entries?search=SAMPLE');
      assert.equal(search.data[0].key, 'folder/sample.sh');
      const check = async (versions) =>
        (await success('/api/scripts/entries/check', 'POST', versions)).current;
      assert.equal(await check(search.versions), true);
      await fs.writeFile(file('folder/new.js'), 'another');
      assert.equal(await check(search.versions), false);
      assert.equal(await check([['absent', null]]), true);
      for (const name of ['link', '.git', '../config']) {
        assert.equal(
          (
            await compare(
              '/api/scripts/entries?path=' + encodeURIComponent(name),
            )
          ).status,
          403,
        );
        assert.equal(await check([[name, null]]), false);
      }
      assert.equal((await compare('/api/scripts/entries?extra=1')).status, 400);
      assert.equal(
        (await compare('/api/scripts/entries?folders=bad')).status,
        400,
      );
    },
  );

  await t.test(
    'Script search resumes after an empty 512-entry page',
    async () => {
      for (let i = 0; i < 10; i++) {
        await Promise.all(
          Array.from({ length: 52 }, (_, j) =>
            fs.writeFile(file('scan-' + (i * 52 + j)), ''),
          ),
        );
      }
      await fs.writeFile(file('zzz-needle.js'), 'end');
      const a = await success('/api/scripts/entries?search=needle');
      assert.deepEqual(a.data, []);
      assert.ok(a.next);
      const b = await success(
        '/api/scripts/entries?search=needle&after=' +
          encodeURIComponent(a.next),
      );
      assert.equal(b.data[0].title, 'zzz-needle.js');
      assert.equal(b.next, null);
    },
  );

  await t.test(
    'Script binary downloads, Unicode attachment and byte ranges match develop',
    async () => {
      const bytes = Buffer.alloc(160 * 1024 + 11);
      for (let i = 0; i < bytes.length; i++) bytes[i] = i % 251;
      const filename = '青龙 1.js';
      await fs.writeFile(file('folder/' + filename), bytes);
      const download = async (port, range) => {
        const response = await fetch(
          'http://127.0.0.1:' + port + '/panel/api/scripts/download',
          {
            method: 'POST',
            headers: {
              ...auth,
              'content-type': 'application/json',
              ...(range ? { range } : {}),
            },
            body: JSON.stringify({ path: 'folder', filename }),
            signal: AbortSignal.timeout(6000),
          },
        );
        const headers = {};
        for (const key of [
          'content-type',
          'content-length',
          'content-disposition',
          'content-range',
          'accept-ranges',
          'etag',
          'last-modified',
          'x-ratelimit-limit',
        ]) {
          headers[key] = response.headers.get(key);
        }
        return {
          status: response.status,
          headers,
          body: Buffer.from(await response.arrayBuffer()),
        };
      };
      for (const range of [undefined, 'bytes=65531-65557', 'bytes=-13']) {
        const [original, native] = await Promise.all(
          ports.map((port) => download(port, range)),
        );
        assert.equal(native.status, range ? 206 : 200);
        assert.deepEqual(native.headers, original.headers);
        assert.equal(native.headers['x-ratelimit-limit'], '600');
        assert.ok(native.body.equals(original.body));
        if (!range) {
          nativeResponses.confirmBinary(
            'POST /api/scripts/download',
            native,
            bytes,
          );
        } else {
          nativeResponses.record('POST /api/scripts/download', native);
        }
      }
      const blocked = await compare('/api/scripts/download', 'POST', {
        filename: 'link/private.txt',
      });
      assert.equal(JSON.parse(blocked.body).code, 403);
      assert.equal(
        (await compare('/api/scripts/download', 'POST', {})).status,
        400,
      );
      for (const port of ports) {
        const missing = await call(port, '/api/scripts/download', 'POST', {
          filename: 'missing.sh',
        });
        assert.equal(missing.status, 404);
      }
    },
  );

  await t.test(
    'Script read permission includes version checks and excludes execution',
    async () => {
      const previous = await shareStore.getApps();
      const exp = Math.floor(Date.now() / 1000) + 1000;
      const app = {
        name: 'script-fixture',
        scopes: ['scripts:read'],
        tokens: [{ value: 'fixture-read', expiration: exp }],
      };
      const bearer = { authorization: 'Bearer fixture-read' };
      try {
        await shareStore.updateApps([app]);
        const page = await compare(
          '/open/scripts/entries?path=folder',
          'GET',
          undefined,
          bearer,
        );
        assert.equal(page.status, 200);
        const check = await compare(
          '/open/scripts/entries/check',
          'POST',
          JSON.parse(page.body).versions,
          bearer,
        );
        assert.equal(JSON.parse(check.body).current, true);
        const download = await compare(
          '/open/scripts/download',
          'POST',
          { filename: 'token.json' },
          bearer,
        );
        assert.equal(download.body, 'script file');
        for (const action of ['run', 'stop']) {
          assert.equal(
            (
              await compare(
                '/open/scripts/' + action,
                'PUT',
                { filename: 'no.sh' },
                bearer,
              )
            ).status,
            401,
          );
        }
        assert.equal(
          (
            await compare(
              '/open/scripts/detail?file=token.json',
              'GET',
              undefined,
              bearer,
            )
          ).status,
          200,
        );
        await shareStore.updateApps([
          { ...app, tokens: [{ value: 'fixture-read', expiration: 1 }] },
        ]);
        assert.equal(
          (
            await compare(
              '/open/scripts/detail?file=token.json',
              'GET',
              undefined,
              bearer,
            )
          ).status,
          401,
        );
      } finally {
        await shareStore.updateApps(previous || []);
      }
    },
  );

  const gone = async (name) =>
    fs.stat(file(name)).then(
      () => false,
      (e) => e.code === 'ENOENT',
    );
  for (const [label, port] of [
    ['develop', addresses.node],
    ['Rust', addresses.native],
  ]) {
    await t.test(
      'Script task wrapper delivers stdout and stderr to both transports on ' +
        label,
      async (t) => {
        const read = await listen(t, port, token, 'websocket');
        const readPoll = await listen(t, port, token, 'xhr-polling');
        const body = {
          filename: 'sample.sh',
          path: 'folder',
          content: "printf 'out-青龙\\n'\nprintf 'err-实时\\n' >&2\n",
        };
        const result = await call(port, '/panel/api/scripts/run/', 'PUT', body);
        assert.equal(result.status, 200, result.body);
        const pid = JSON.parse(result.body).data;
        assert.ok(Number.isInteger(pid) && pid > 1);
        await until(
          () =>
            [read(), readPoll()].every(
              (s) => s.includes('out-青龙') && s.includes('err-实时'),
            ),
          'both outputs on ' + label,
        );
        await until(() => gone('folder/sample.swap.sh'), 'swap removal');
        assert.equal(
          await fs.readFile(file('folder/sample.sh'), 'utf8'),
          'echo 青龙\n',
        );
        if (port === addresses.native)
          nativeResponses.confirm('PUT /api/scripts/run', result);
      },
    );

    await t.test(
      'Script stop waits for the owned task and releases the editor buffer on ' +
        label,
      async (t) => {
        const read = await listen(t, port, token, 'websocket');
        const run = await call(port, '/api/scripts/run', 'PUT', {
          filename: 'stop.sh',
          content:
            "printf 'script-started\\n'\nsleep 20\nprintf 'unexpected-finish\\n'\n",
        });
        const pid = JSON.parse(run.body).data;
        assert.ok(Number.isInteger(pid) && pid > 1, run.body);
        await until(() => read().includes('script-started'), 'long task');
        if (port === addresses.native) {
          const other = await call(port, '/api/scripts/stop', 'PUT', {
            filename: 'other.sh',
            pid,
          });
          assert.equal(other.status, 200);
          assert.doesNotThrow(() => process.kill(pid, 0));
          const duplicate = await call(port, '/api/scripts/run', 'PUT', {
            filename: 'stop.sh',
            content: 'exit 0',
          });
          assert.equal(duplicate.status, 409);
        }
        const stop = await call(port, '/api/scripts/stop', 'PUT', {
          filename: 'stop.sh',
          pid,
        });
        assert.deepEqual(JSON.parse(stop.body), { code: 200 });
        await until(() => gone('stop.swap.sh'), 'stopped buffer cleanup');
        await until(() => {
          try {
            process.kill(pid, 0);
            return false;
          } catch (e) {
            return e.code === 'ESRCH';
          }
        }, 'task exit');
        assert.ok(!read().includes('unexpected-finish'));
        if (port === addresses.native)
          nativeResponses.confirm('PUT /api/scripts/stop', stop);
      },
    );
  }
  await t.test(
    'Script validation, path containment and existing editor files',
    async () => {
      for (const body of [
        {},
        { filename: '' },
        { filename: 'a.sh', content: 4 },
        { filename: 'a.sh', extra: true },
      ]) {
        assert.equal(
          (await compare('/api/scripts/run', 'PUT', body)).status,
          400,
        );
      }
      const denied = await compare('/api/scripts/run', 'PUT', {
        path: '../outside',
        filename: 'sample.sh',
      });
      assert.equal(JSON.parse(denied.body).code, 403);
      await fs.writeFile(file('kept.swap.sh'), 'original');
      const conflict = await call(addresses.native, '/api/scripts/run', 'PUT', {
        filename: 'kept.sh',
        content: 'exit 0',
      });
      assert.equal(conflict.status, 409);
      assert.equal(await fs.readFile(file('kept.swap.sh'), 'utf8'), 'original');
    },
  );
  await t.test(
    'Script launch failure releases its slot and removes only the temporary file',
    async () => {
      const task = path.join(dir, 'bin', 'task');
      await fs.rename(task, task + '.disabled');
      try {
        const res = await call(addresses.native, '/api/scripts/run', 'PUT', {
          filename: 'missing.sh',
          content: 'echo unused',
        });
        assert.equal(res.status, 500);
        assert.ok(await gone('missing.swap.sh'));
      } finally {
        await fs.rename(task + '.disabled', task);
      }
    },
  );

  await t.test(
    'Script logs reach the surviving session after the first session is revoked',
    async (t) => {
      const port = addresses.native;
      const second = sign({
        exp: Math.floor(Date.now() / 1000) + 3600,
        data: 'second-script-session',
      });
      await save({
        tokens: { desktop: [{ value: token }, { value: second }] },
      });
      const revoked = await listen(t, port, token, 'websocket');
      const other = await listen(t, port, second, 'xhr-streaming');
      try {
        const task = await call(port, '/api/scripts/run', 'PUT', {
          filename: 'events.sh',
          content:
            "printf 'event-one\\n'\nfor i in {1..100};do [[ -e \"$QL_DATA_DIR/release\" ]] && break;sleep 0.05;done\nprintf 'event-two\\n'\n",
        });
        assert.equal(task.status, 200);
        await until(
          () =>
            revoked().includes('event-one') && other().includes('event-one'),
          'first event',
        );
        await save({ tokens: { desktop: [{ value: second }] } });
        await until(
          () => revoked.closed?.code === '401',
          'revocation during execution',
        );
        await fs.writeFile(path.join(dir, 'release'), 'ok');
        await until(() => other().includes('event-two'), 'second event');
        await until(() => gone('events.swap.sh'), 'revoked task cleanup');
        assert.ok(!revoked().includes('event-two'));
      } finally {
        await save({ tokens: { desktop: [{ value: token }] } });
      }
    },
  );

  await t.test(
    'Script Open API write scope runs and stops its own task without supplying a PID',
    async (t) => {
      const previous = await shareStore.getApps();
      const app = {
        name: 'script-writer',
        scopes: ['scripts'],
        tokens: [
          {
            value: 'fixture-write',
            expiration: Math.floor(Date.now() / 1000) + 600,
          },
        ],
      };
      const bearer = { authorization: 'Bearer fixture-write' };
      try {
        await shareStore.updateApps([app]);
        const read = await listen(t, addresses.native, token, 'websocket');
        const run = await call(
          addresses.native,
          '/open/scripts/run',
          'PUT',
          {
            filename: 'owned.sh',
            content: "printf 'open-start\\n'\nsleep 15\n",
          },
          bearer,
        );
        assert.equal(run.status, 200);
        await until(() => read().includes('open-start'), 'scoped task start');
        const stop = await call(
          addresses.native,
          '/open/scripts/stop',
          'PUT',
          { filename: 'owned.sh' },
          bearer,
        );
        assert.equal(stop.status, 200);
        await until(() => gone('owned.swap.sh'), 'scoped task stop');
      } finally {
        await shareStore.updateApps(previous || []);
      }
    },
  );
}

module.exports = { prepare, exercise };
