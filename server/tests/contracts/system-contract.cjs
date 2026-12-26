// Only run in the offline disposable dev container. These tests write system
// configuration, launch the real maintenance CLI and rotate fixture credentials.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const https = require('node:https');
const { execFileSync } = require('node:child_process');
const { randomBytes } = require('node:crypto');
const { once } = require('node:events');
const { setTimeout: sleep } = require('node:timers/promises');
const test = require('node:test');
const SockJS = require('sockjs-client');

async function until(predicate, label) {
  for (let i = 0; i < 260; i++) {
    const result = await predicate();
    if (result) return result;
    await sleep(50);
  }
  assert.fail('timeout waiting for ' + label);
}

module.exports = async function systems(t, ctx, mark) {
  assert.equal(process.env.QL_OFFLINE_SYSTEM_TEST, '1');
  assert.ok(fs.existsSync('/.dockerenv'));
  const { dir, db, node, rust, call } = ctx;
  const both = [node, rust];
  const root = '/api/system/';
  const dest = (file) => path.join(dir, file);
  const config = () =>
    JSON.parse(
      db.prepare("SELECT info FROM Auths WHERE type='systemConfig'").get().info,
    );
  const read = (file) => fs.readFileSync(file, 'utf8');
  const run = (binary, args) =>
    execFileSync(binary, args, { encoding: 'utf8' }).trim();
  const bin = (file, script) =>
    fs.writeFileSync(
      dest('bin/' + file),
      '#!/bin/bash\nset -eu\n' + script + '\n',
      { mode: 0o700 },
    );
  const put = async (addr, suffix, body, code = 200) => {
    const r = await call(addr, root + suffix, 'PUT', body, ctx.token);
    assert.equal(r.status, 200, suffix + ' HTTP ' + r.status);
    assert.equal(r.body?.code, code, suffix + ' code ' + r.body?.code);
    return r.body;
  };
  const raw = (addr, suffix, body, multipart = false) =>
    fetch(addr + root + suffix, {
      method: 'PUT',
      headers: {
        authorization: 'Bearer ' + ctx.token,
        ...(multipart ? {} : { 'content-type': 'application/json' }),
      },
      body: multipart ? body : JSON.stringify(body),
      signal: AbortSignal.timeout(16000),
    });
  const done = (suffix, kind = 'matched') => mark('PUT ' + root + suffix, kind);
  const status = async (addr) => {
    const r = await call(
      addr,
      root + 'update-status',
      'GET',
      undefined,
      ctx.token,
    );
    assert.equal(r.status, 200);
    assert.equal(r.body.code, 200);
    return r.body.data;
  };
  await t.test(
    'cleanup interval immediate run, replacement and cancellation',
    async () => {
      const suffix = 'config/log-remove-frequency';
      const results = [];
      for (const addr of both) {
        const file = dest('cleanup-runs');
        fs.rmSync(file, { force: true });
        const replies = [];
        for (const value of [7, 9, null]) {
          replies.push(await put(addr, suffix, { logRemoveFrequency: value }));
          assert.equal(config().logRemoveFrequency, value);
          if (value)
            await until(
              () => fs.existsSync(file) && read(file).includes(value + '\n'),
              'cleanup invocation',
            );
        }
        assert.equal(read(file), '7\n9\n');
        results.push(replies);
      }
      assert.deepEqual(...results);
      done(suffix);
    },
  );
  await t.test('timezone switch and default zone', async () => {
    const suffix = 'config/timezone';
    for (const timezone of ['UTC', '']) {
      const results = [];
      for (const addr of both) {
        results.push(await put(addr, suffix, { timezone }));
        const expected = timezone || 'Asia/Shanghai';
        assert.equal(config().timezone, expected);
        assert.equal(read('/etc/timezone').trim(), expected);
        assert.equal(
          fs.realpathSync('/etc/localtime'),
          fs.realpathSync('/usr/share/zoneinfo/' + expected),
        );
      }
      assert.deepEqual(...results);
    }
    done(suffix);
  });
  await t.test(
    'global SSH key install, owner-only permissions and removal',
    async () => {
      const suffix = 'config/global-ssh-key';
      const results = [];
      for (const addr of both) {
        const replies = [];
        for (const globalSshKey of ['fixture-only', '']) {
          const { data } = await put(addr, suffix, { globalSshKey });
          assert.equal(data.info.globalSshKey, globalSshKey);
          assert.equal(config().globalSshKey, globalSshKey);
          replies.push([data.id, data.type, Object.keys(data.info).sort()]);
          const key = dest('ssh.d/~global_global');
          assert.equal(fs.existsSync(key), !!globalSshKey);
          assert.equal(fs.existsSync(key + '.config'), !!globalSshKey);
          if (globalSshKey) {
            assert.equal(read(key).trim(), globalSshKey);
            assert.equal(fs.statSync(key).mode & 0o777, 0o400);
            assert.ok(read(key + '.config').includes(key));
            if (addr === rust)
              assert.doesNotMatch(
                read(key + '.config'),
                /StrictHostKeyChecking\s+no/i,
              );
          }
        }
        results.push(replies);
      }
      assert.deepEqual(...results);
      done(suffix);
    },
  );
  await t.test('pip config set and clear with real pip', async () => {
    const suffix = 'config/python-mirror';
    const results = [];
    for (const addr of both) {
      const pythonMirror = 'https://mirror.invalid/simple';
      results.push([await put(addr, suffix, { pythonMirror })]);
      assert.equal(config().pythonMirror, pythonMirror);
      assert.equal(
        run('pip3', ['config', 'get', 'global.index-url']),
        pythonMirror,
      );
      results.at(-1).push(await put(addr, suffix, { pythonMirror: '' }));
      assert.equal(config().pythonMirror, '');
      // Clearing the setting must remove the key, even if the value changed.
      assert.doesNotMatch(
        run('pip3', ['config', 'list']),
        /^global\.index-url\s*=/m,
      );
    }
    assert.deepEqual(...results);
    done(suffix);
  });
  await t.test(
    'pnpm & Debian mirror progress, exit handling and persistence',
    async (st) => {
      // Discard the previous dependency test's package-manager doubles.
      fs.rmSync(dest('bin/pnpm'), { force: true });
      const pnpm = run('sh', ['-c', 'command -v pnpm']);
      bin(
        'pnpm',
        'if [[ "$1" == config ]];then exec "' +
          pnpm +
          '" "$@";fi\necho "$*" >> "$QL_DIR/pnpm-other"',
      );
      bin(
        'apt-get',
        'echo "$*" >> "$QL_DIR/apt-calls"\necho warning >&2\nif [[ -f "$QL_DIR/apt-fail" ]];then exit 1;fi',
      );
      const file = '/etc/apt/sources.list.d/debian.sources';
      const third =
        'Types: deb\nURIs: https://third.invalid/linux/debian\nSuites: stable\nComponents: main\nSigned-By: /usr/share/keyrings/custom.gpg\n';
      const original =
        'Types: deb\nURIs: http://deb.debian.org/debian\nSuites: stable\nComponents: main\nSigned-By: /usr/share/keyrings/debian-archive-keyring.gpg\n\n' +
        third;
      for (const addr of both) {
        const events = [];
        const ws = new SockJS(addr + '/api/ws?token=' + ctx.token, null, {
          transports: ['websocket'],
        });
        st.after(() => ws.close());
        ws.onmessage = ({ data }) => events.push(JSON.parse(data));
        await until(() => ws.readyState === SockJS.OPEN, 'socket connection');
        const change = async (suffix, payload, type) => {
          events.length = 0;
          const response = await raw(addr, 'config/' + suffix, payload);
          assert.equal(response.status, 200, suffix);
          assert.ok(Number(response.headers.get('ql-task-pid')) > 1, suffix);
          assert.equal(await response.text(), '');
          await until(
            () =>
              events.some((e) => e.type === type && e.status === 'completed'),
            type,
          );
        };
        const mirror =
          'https://mirror.invalid/' + (addr === node ? 'node' : 'rust');
        await change('node-mirror', { nodeMirror: mirror }, 'updateNodeMirror');
        assert.equal(config().nodeMirror, mirror);
        assert.equal(
          run('sh', ['-c', 'cd && pnpm config get registry']),
          mirror,
        );
        await change('node-mirror', { nodeMirror: '' }, 'updateNodeMirror');
        assert.equal(config().nodeMirror, '');
        fs.writeFileSync(file, original);
        const linuxMirror =
          addr === node ? 'https://one.invalid' : 'https://two.invalid';
        await change('linux-mirror', { linuxMirror }, 'updateLinuxMirror');
        await until(
          () => config().linuxMirror === linuxMirror,
          'Linux mirror commit',
        );
        assert.ok(read(file).includes(linuxMirror + '/debian'));
        assert.ok(read(file).includes(third.trim()));
        fs.writeFileSync(dest('apt-fail'), '1');
        await change(
          'linux-mirror',
          { linuxMirror: 'https://fail.invalid' },
          'updateLinuxMirror',
        );
        fs.unlinkSync(dest('apt-fail'));
        assert.equal(config().linuxMirror, linuxMirror);
        ws.close();
      }
      assert.equal(
        read(dest('apt-calls')),
        'update --error-on=any\n'.repeat(4),
      );
      done('config/node-mirror');
      done('config/linux-mirror');
    },
  );

  await t.test(
    'command stdout, stderr, persistent log and stop by PID',
    async () => {
      bin(
        'task',
        'echo "out:$*"\nif [[ "$1" == slow.sh ]]; then sleep 30;exit;fi\nsleep 0.25\necho err >&2\nsleep 0.25',
      );
      // Receiving HTTP headers only proves a PID has been allocated. Wait for
      // actual output before testing whether stopping preserves the stream.
      const running = async (addr, command) => {
        const response = await raw(addr, 'command-run', { command });
        assert.equal(response.status, 200);
        const pid = Number(response.headers.get('ql-task-pid'));
        assert.ok(pid > 1);
        const reader = response.body.getReader();
        let text = '';
        while (!text.includes('out:slow')) {
          const { done, value } = await reader.read();
          assert.equal(done, false, 'task closed before first output');
          text += Buffer.from(value).toString();
        }
        assert.ok(fs.existsSync('/proc/' + pid));
        return {
          pid,
          async finish() {
            for (;;) {
              const { done, value } = await reader.read();
              if (done) break;
              text += Buffer.from(value).toString();
            }
            assert.match(text, /out:slow/);
            await until(() => !fs.existsSync('/proc/' + pid), 'task exit');
          },
        };
      };
      const paths = [];
      for (const addr of both) {
        const response = await raw(addr, 'command-run', {
          command: 'task demo.sh "arg with spaces"',
        });
        assert.equal(response.status, 200);
        assert.ok(Number(response.headers.get('ql-task-pid')) > 1);
        const name = decodeURIComponent(response.headers.get('ql-task-log'));
        assert.match(name, /\/\d{4}(-\d{2}){5}-\d{3}\.log$/);
        paths.push(path.dirname(name));
        const text = await response.text();
        assert.match(text, /out:demo.sh arg with spaces/);
        assert.match(text, /err/);
        const log = dest('log/' + name);
        await until(
          () =>
            fs.existsSync(log) &&
            read(log).includes('out:demo') &&
            read(log).includes('err'),
          (addr === rust ? 'Rust' : 'develop') + ' task log ' + name,
        );
        const source = addr === rust ? 'Rust' : 'develop';
        t.diagnostic(source + ' stream and file received');
        const { pid, finish } = await running(addr, 'slow.sh');
        t.diagnostic(source + ' streaming before termination');
        assert.deepEqual(await put(addr, 'command-stop', { pid }), {
          code: 200,
        });
        t.diagnostic(source + ' stop acknowledged');
        await finish();
      }
      t.diagnostic('stop by command');
      assert.equal(...paths);
      await put(rust, 'command-stop', { pid: process.pid }, 400);
      const slow = await running(rust, 'task slow.sh');
      await put(rust, 'command-stop', { command: 'slow.sh' });
      await slow.finish();
      // Separately exercise cancellation before the first line is guaranteed.
      const early = await raw(rust, 'command-run', { command: 'slow.sh' });
      assert.equal(early.status, 200);
      const pid = Number(early.headers.get('ql-task-pid'));
      assert.ok(pid > 1);
      await put(rust, 'command-stop', { pid });
      await early.text();
      await until(() => !fs.existsSync('/proc/' + pid), 'immediate stop');
      t.diagnostic('Rust immediate stop exited');
      done('command-run');
      done('command-stop');
    },
  );
  await t.test(
    'develop and Rust exchange archives and keep a failed import out of the live tree',
    async () => {
      for (const file of [
        'scripts/demo.sh',
        'script-history/example',
        'upload/item',
      ]) {
        fs.mkdirSync(path.dirname(dest(file)), { recursive: true });
        fs.writeFileSync(dest(file), file);
      }
      const archives = [];
      const entries = [];
      for (const addr of both) {
        const res = await raw(addr, 'data/export', {
          type: ['base', 'config', 'scripts'],
        });
        assert.equal(res.status, 200);
        assert.match(res.headers.get('content-disposition') || '', /data.tgz/);
        const buf = Buffer.from(await res.arrayBuffer());
        const list = execFileSync('tar', ['-tzf', '-'], {
          input: buf,
          encoding: 'utf8',
        })
          .trim()
          .split('\n')
          .sort();
        for (const member of [
          'db/database.sqlite',
          'config/config.sh',
          'upload/item',
          'scripts/demo.sh',
          'script-history/example',
        ])
          assert.ok(list.includes('data/' + member), member);
        entries.push(list);
        archives.push(buf);
        assert.equal(
          (await raw(addr, 'data/export', { type: ['unknown'] })).status,
          400,
        );
      }
      assert.deepEqual(...entries);
      done('data/export');
      const upload = async (addr, bytes) => {
        const form = new FormData();
        form.append('data', new Blob([bytes]), 'data.tgz');
        const r = await raw(addr, 'data/import', form, true);
        assert.equal(r.status, 200);
        return r.json();
      };
      fs.writeFileSync(dest('scripts/demo.sh'), 'live');
      for (const [i, addr] of both.entries()) {
        fs.rmSync(dest('.tmp/data'), { recursive: true, force: true });
        const result = await upload(addr, archives[1 - i]);
        assert.equal(result.code, 200);
        assert.deepEqual(result.data.trim().split('\n').sort(), entries[1 - i]);
        assert.equal(
          read(dest('.tmp/data/scripts/demo.sh')),
          'scripts/demo.sh',
        );
        assert.equal(read(dest('scripts/demo.sh')), 'live');
      }
      const unsafe = execFileSync('python3', [
        '-c',
        "import sys,tarfile\nt=tarfile.open(fileobj=sys.stdout.buffer,mode='w|gz')\nm=tarfile.TarInfo('data/scripts/link');m.type=tarfile.SYMTYPE;m.linkname='../db';t.addfile(m);t.close()",
      ]);
      for (const data of [unsafe, Buffer.from('invalid')]) {
        assert.equal((await upload(rust, data)).code, 400);
        assert.equal(
          read(dest('.tmp/data/scripts/demo.sh')),
          'scripts/demo.sh',
        );
      }
      done('data/import');
    },
  );
  await t.test(
    'loopback TLS version check and malformed version',
    async (st) => {
      let version = '9.9.9';
      const server = https.createServer(
        {
          key: read('/work/version-tls/server.key'),
          cert: read('/work/version-tls/server.crt'),
        },
        (req, res) => {
          if (!req.url.startsWith('/version.yaml?')) res.writeHead(404);
          res.end(
            'version: ' +
              version +
              '\nchangeLogLink: https://example.invalid/notes\nchangeLog: |\n  local note\n',
          );
        },
      );
      server.listen(443, '127.0.0.1');
      await once(server, 'listening');
      st.after(() => {
        server.closeAllConnections();
        server.close();
      });
      for (version of ['9.9.9', '1.1.1', 'bad']) {
        const results = [];
        for (const addr of both) {
          const value = await put(
            addr,
            'update-check',
            {},
            version === 'bad' ? 400 : 200,
          );
          if (version !== 'bad') {
            // The fixture serves a version announcement but no native index.
            if (addr === rust && version === '9.9.9') {
              assert.equal(value.data.hasNewVersion, false);
              assert.equal(value.data.nativeAvailable, null);
            } else {
              assert.equal(value.data.hasNewVersion, version === '9.9.9');
            }
          }
          results.push(value.data);
        }
        if (version === '9.9.9') {
          assert.deepEqual(results[1], {
            ...results[0],
            nativeAvailable: null,
            hasNewVersion: false,
          });
        } else {
          assert.deepEqual(...results);
        }
      }
      done('update-check');
    },
  );
  await t.test(
    'maintenance lock, worker liveness, bounded log, offline launch and failed package verification',
    async () => {
      const state = dest('.tmp/panel-upgrade.json');
      const log = dest('.tmp/panel-upgrade.log');
      const clean = () => {
        for (const file of [state, log]) fs.rmSync(file, { force: true });
      };
      clean();
      for (const addr of both)
        assert.deepEqual(await status(addr), { status: 'idle' });
      for (const [suffix, action, body] of [
        ['update', 'download', {}],
        ['reload', 'apply', { type: 'system' }],
      ]) {
        const active = {
          id: 'test',
          action,
          status: 'running',
          pid: process.pid,
          startedAt: Date.now(),
        };
        fs.writeFileSync(state, JSON.stringify(active));
        fs.writeFileSync(log, 'x'.repeat(35000) + 'END');
        for (const addr of both) {
          const s = await status(addr);
          assert.ok(s.log.length === 32768 && s.log.endsWith('END'));
          assert.ok(
            require('node:util').isDeepStrictEqual(
              { ...active, log: s.log },
              s,
            ),
          );
          const job = await put(addr, suffix, body);
          assert.ok(require('node:util').isDeepStrictEqual(job.data, s));
          await put(
            addr,
            suffix === 'update' ? 'reload' : 'update',
            suffix === 'update' ? { type: 'system' } : {},
            400,
          );
        }
        fs.writeFileSync(state, JSON.stringify({ ...active, pid: 2147483647 }));
        const a = await status(node);
        assert.equal(a.status, 'failed');
        assert.ok(
          require('node:util').isDeepStrictEqual(a, await status(rust)),
        );
        clean();
      }
      mark('GET ' + root + 'update-status', 'matched');
      for (const addr of both) {
        await put(addr, 'reload', { type: 'invalid' }, 400);
        await put(addr, 'reload', { type: 'system' }, 400);
        clean();
        const { data } = await put(addr, 'update', {});
        assert.equal(data.action, 'download');
        assert.equal(data.status, 'starting');
        await until(async () => {
          const s = await status(addr);
          return s.id === data.id && s.status === 'failed';
        }, 'offline worker failure');
        clean();
      }
      done('update');
      done('reload', 'partial');
    },
  );
  await t.test(
    'reset counters and credentials, retire sessions and log in again',
    async () => {
      const suffix = 'auth/reset';
      for (const addr of both) {
        await put(addr, suffix, { password: 'admin' }, 400);
        await put(addr, suffix, { retries: 0 });
        const password = randomBytes(24).toString('hex');
        const username = 'isolated';
        await put(addr, suffix, {
          username,
          password,
          twoFactorActivated: false,
        });
        for (const other of both)
          assert.equal(
            (await call(other, '/api/user', 'GET', undefined, ctx.token))
              .status,
            401,
          );
        const response = await call(addr, '/api/user/login', 'POST', {
          username,
          password,
        });
        assert.equal(response.body?.code, 200);
        ctx.token = response.body.data.token;
        assert.ok(ctx.token);
        for (const other of both)
          assert.equal(
            (await call(other, '/api/user', 'GET', undefined, ctx.token))
              .status,
            200,
          );
      }
      done(suffix);
    },
  );
};

if (require.main === module)
  test('isolated system differential', { timeout: 130000 }, async (t) => {
    const ctx = await require('./standalone-fixture.cjs')(t);
    const seen = new Set();
    await module.exports(t, ctx, (k) => seen.add(k));
    assert.equal(seen.size, 15);
  });
