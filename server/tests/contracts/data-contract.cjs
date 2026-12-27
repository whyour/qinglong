const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const path = require('node:path');
const { randomUUID } = require('node:crypto');

module.exports = async function dataContract(
  t,
  {
    addresses,
    request,
    token,
    auth,
    save,
    dir,
    nativeResponses,
    reference,
    setLang,
    referenceRoot,
    sequelize,
  },
) {
  const { shareStore } = require('../../../back/shared/store');
  const { node, native } = addresses;
  const env = '/api/envs';
  const config = '/api/configs';
  const cfg = (name) => path.join(dir, 'config', name);
  const preload = (name) => path.join(dir, 'shell', 'preload', name);
  const names = ['env.sh', 'env.js', 'env.py'];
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
  const diff = async (url, method = 'GET', body, headers = auth) => {
    const [a, b] = await Promise.all(
      [node, native].map((p) => call(p, url, method, body, headers)),
    );
    assert.deepEqual(
      b,
      a,
      method +
        ' ' +
        url +
        ' ' +
        b.status +
        ' vs ' +
        a.status +
        ' ' +
        b.body.slice(0, 120) +
        ' vs ' +
        a.body.slice(0, 120),
    );
    return b;
  };
  const data = (res) => {
    assert.equal(res.status, 200, res.body.slice(0, 140));
    const result = JSON.parse(res.body);
    assert.equal(result.code, 200);
    return result.data;
  };
  const files = () =>
    Promise.all(names.map((name) => fs.readFile(preload(name), 'utf8')));
  const reset = async () => {
    await sequelize.query('DELETE FROM Envs');
    await sequelize.query("DELETE FROM sqlite_sequence WHERE name='Envs'");
    for (const name of names) await fs.rm(preload(name), { force: true });
  };
  const upload = (port, body, headers = auth) => {
    const boundary = 'fixture-' + randomUUID();
    // Only the JSON content is used. The client filename must not become a path.
    const raw =
      '--' +
      boundary +
      '\r\nContent-Disposition: form-data; name="env"; filename="env.json"\r\nContent-Type: application/json\r\n\r\n' +
      body +
      '\r\n--' +
      boundary +
      '--\r\n';
    return request(
      port,
      env + '/upload',
      'POST',
      {
        ...headers,
        'content-type': 'multipart/form-data; boundary=' + boundary,
      },
      raw,
    );
  };
  const normalize = (value) =>
    JSON.parse(
      JSON.stringify(value, (key, val) => {
        if (key === 'timestamp' && val) {
          assert.ok(Number.isFinite(Date.parse(val)));
          return val.replace(/^.* GMT/, 'GMT');
        }
        if ((key === 'createdAt' || key === 'updatedAt') && val) {
          assert.equal(new Date(val).toISOString(), val);
          return '<utc>';
        }
        return val;
      }),
    );
  await save({ tokens: { desktop: [{ value: token }] } });
  await fs.mkdir(preload(''), { recursive: true });
  await fs.cp(path.join(referenceRoot, 'sample'), path.join(dir, 'sample'), {
    recursive: true,
  });
  await t.test(
    'Environment mutations match develop on SQLite rows and three task files at every step',
    async () => {
      const script = async (port) => {
        await reset();
        const results = [];
        const record = async (method, url, body) => {
          const res =
            url === '/upload'
              ? await upload(port, JSON.stringify(body))
              : await call(port, env + url, method, body);
          const response = data(res);
          const snapshot = data(await diff(env));
          const content = await files();
          const key =
            method + ' ' + env + (url === '/1/move' ? '/' + ':id/move' : url);
          results.push({
            key,
            res,
            comparable: {
              response: normalize(JSON.parse(res.body)),
              snapshot: normalize(snapshot),
              content,
            },
          });
          return { response, snapshot, content };
        };
        const initial = await record('POST', '', [
          {
            name: 'SAME',
            value: " a'\\b\n中 ",
            remarks: '测试',
            labels: [' x ', 'y'],
          },
          { name: 'SAME', value: '2', labels: null },
          { name: 'OTHER', value: '%E9%9D%92', remarks: 'encoded' },
        ]);
        assert.equal(initial.response[0].position, 4499990000000000);
        assert.deepEqual(initial.response[0].labels, ['x', 'y']);
        assert.equal(initial.snapshot.length, 3);
        assert.ok(initial.content[0].includes("a'\\''\\b\n中 &2"));
        assert.ok(initial.content[1].includes('process.env["SAME"]'));
        assert.ok(initial.content[2].includes("os.environ['SAME']"));
        assert.equal(
          data(
            await diff(
              '/panel' + env + '/?searchValue=' + encodeURIComponent('青'),
            ),
          )[0].name,
          'OTHER',
        );
        assert.equal(
          data(
            await diff(env + '?searchValue=' + encodeURIComponent('测试')),
          )[0].id,
          1,
        );
        assert.equal(data(await diff(env + '?searchValue=oth')).length, 1);
        const update = await record('PUT', '', {
          id: '1',
          name: 'SAME',
          value: 'one',
          remarks: null,
        });
        assert.deepEqual(update.response.labels, ['x', 'y']);
        assert.equal(update.response.remarks, '');
        assert.equal(
          (await record('PUT', '/disable', [1])).snapshot.find(
            (v) => v.id === 1,
          ).status,
          1,
        );
        assert.equal(
          (await record('PUT', '/enable', ['1'])).snapshot.find(
            (v) => v.id === 1,
          ).status,
          0,
        );
        const added = await record('POST', '/labels', {
          ids: [2, 1, 1],
          labels: [' x ', 'new', 'new'],
        });
        assert.deepEqual(added.response[0].labels, ['x', 'y', 'new']);
        assert.deepEqual(
          (await record('DELETE', '/labels', { ids: [1, 2], labels: ['x'] }))
            .response[0].labels,
          ['y', 'new'],
        );
        const moved = await record('PUT', '/1/move', {
          fromIndex: 0,
          toIndex: 1,
        });
        assert.deepEqual(
          moved.snapshot.map((v) => v.id),
          [2, 1, 3],
        );
        assert.ok(moved.content[0].includes("SAME='2&one'"));
        assert.equal((await record('PUT', '/pin', [3])).snapshot[0].id, 3);
        assert.equal((await record('PUT', '/unpin', [3])).snapshot[0].id, 2);
        assert.equal(
          (await record('PUT', '/name', { ids: [1, 2], name: 'RENAMED' }))
            .snapshot[0].name,
          'RENAMED',
        );
        const imported = await record('POST', '/upload', {
          name: 'IMPORTED',
          value: 'value',
          id: 999,
          status: 1,
          isPinned: 1,
          labels: ['old'],
        });
        assert.equal(imported.response[0].id, 4);
        assert.equal(imported.response[0].status, 0);
        assert.equal(imported.response[0].isPinned, 0);
        assert.equal((await record('DELETE', '', [2, 3])).snapshot.length, 2);
        return results;
      };
      const expected = await script(node);
      const actual = await script(native);
      assert.equal(actual.length, expected.length);
      for (const [i, row] of actual.entries()) {
        assert.deepEqual(row.comparable, expected[i].comparable, row.key);
        nativeResponses.confirm(row.key, row.res);
      }
      const all = await diff(env);
      const one = await diff(env + '/1');
      assert.equal(data(all).length, 2);
      assert.equal(data(one).value, 'one');
      assert.equal(data(one).securityBlocked, undefined);
      nativeResponses.confirm('GET ' + env, all);
      nativeResponses.confirm('GET ' + env + '/:id', one);
      await diff(env, 'HEAD');
    },
  );

  await t.test(
    'Environment validation, conflicts, imports and reserved controls match localized errors',
    async () => {
      const before = await files();
      for (const lang of ['en', 'zh']) {
        await setLang(lang);
        await reference.language(lang);
        for (const [url, method, body, status] of [
          ['', 'POST', [], 200],
          ['', 'POST', {}, 400],
          ['', 'POST', [{}], 400],
          ['', 'POST', [{ name: 'a-b', value: 'x' }], 400],
          ['', 'POST', [{ name: 'X', value: 'y', extra: true }], 400],
          ['', 'POST', [{ name: 'PYTHONPATH', value: 'x' }], 400],
          ['', 'POST', [{ name: 'RENAMED', value: 'one' }], 409],
          ['', 'PUT', { id: 1, name: 'PATH', value: 'x' }, 400],
          ['/labels', 'POST', { ids: [], labels: [] }, 400],
          ['/labels', 'DELETE', { ids: [1], labels: [' '] }, 400],
          ['/enable', 'PUT', ['abc'], 400],
          ['/disable', 'PUT', [], 400],
          ['/a', 'GET', undefined, 400],
          ['/9999', 'GET', undefined, 500],
          ['/1/move', 'PUT', { fromIndex: 0 }, 400],
          ['/name', 'PUT', { name: 'ql_dir', ids: [1] }, 400],
        ]) {
          const res = await diff(env + url, method, body);
          assert.equal(res.status, status);
          assert.notEqual(JSON.parse(res.body).code, 200);
        }
        for (const raw of [
          '{',
          '[]',
          '{"value":"abc"}',
          '[{"name":"NODE_OPTIONS","value":"v"}]',
        ]) {
          const [left, right] = await Promise.all(
            [node, native].map((p) => upload(p, raw)),
          );
          assert.deepEqual(right, left);
          assert.equal(JSON.parse(right.body).code, 400);
        }
      }
      assert.deepEqual(await files(), before);
    },
  );

  await t.test(
    'Environment legacy controls stay visible and disabled in task files',
    async () => {
      const { EnvModel } = require('../../../back/data/env');
      const entry = await EnvModel.create({
        name: 'pAtH',
        value: 'ignored',
        status: 0,
        position: 0,
        labels: [],
      });
      const id = entry.id;
      const list = data(await diff(env));
      assert.equal(list.find((x) => x.id === id).securityBlocked, true);
      assert.equal((await diff(env + '/enable', 'PUT', [id])).status, 400);
      const fixture = { name: 'QL_URL', value: 'example' };
      data(await call(native, env, 'POST', [fixture]));
      for (const file of await files()) {
        assert.ok(file.includes('QL_URL'));
        assert.ok(!file.includes('ignored'));
      }
      data(await call(node, env + '/disable', 'PUT', [id]));
      assert.equal(data(await diff(env + '/' + id)).status, 1);
      data(await call(native, env, 'DELETE', [id]));
    },
  );

  await t.test(
    'Environment transactions roll back partial imports, file preparation failures and competing duplicates',
    async () => {
      const before = await files();
      const list = await diff(env);
      const batch = [
        { name: 'FIRST', value: 'ok' },
        { name: 'RENAMED', value: 'one' },
      ];
      assert.equal((await upload(native, JSON.stringify(batch))).status, 409);
      assert.deepEqual(await diff(env), list);
      assert.deepEqual(await files(), before);
      const blocked = preload('env.py');
      await fs.rename(blocked, blocked + '.old');
      await fs.mkdir(blocked);
      try {
        const result = await call(native, env, 'PUT', {
          id: 1,
          name: 'RENAMED',
          value: 'discard',
        });
        assert.equal(result.status, 500);
        assert.deepEqual(await diff(env), list);
      } finally {
        await fs.rmdir(blocked);
        await fs.rename(blocked + '.old', blocked);
      }
      assert.deepEqual(await files(), before);
      const requests = await Promise.all(
        [0, 1].map(() =>
          call(native, env, 'POST', [{ name: 'UNIQUE', value: 'once' }]),
        ),
      );
      assert.deepEqual(requests.map((r) => r.status).sort(), [200, 409]);
      assert.equal(data(await diff(env + '?searchValue=UNIQUE')).length, 1);
      assert.ok((await files()).every((s) => s.includes('UNIQUE')));
    },
  );

  await t.test(
    'Environment ordering rebalances narrow gaps and preserves the response before renumbering',
    async () => {
      const traces = [];
      for (const port of [node, native]) {
        await reset();
        data(
          await call(
            port,
            env,
            'POST',
            ['A', 'B', 'C'].map((name) => ({ name, value: name })),
          ),
        );
        await sequelize.query('UPDATE Envs SET position=10000-id*10');
        const moved = data(
          await call(port, env + '/1/move', 'PUT', {
            fromIndex: 0,
            toIndex: 1,
          }),
        );
        const list = data(await diff(env));
        assert.equal(list[0].position, 4499990000000000);
        traces.push({
          moved: normalize(moved),
          list: normalize(list),
          files: await files(),
        });
      }
      assert.deepEqual(traces[1], traces[0]);
    },
  );

  await t.test(
    'Configuration file listing, UTF-8 edits, aliases and sample fallback match develop',
    async () => {
      const samples = await diff(config + '/samples');
      assert.equal(data(samples).length, 3);
      nativeResponses.confirm('GET ' + config + '/samples', samples);
      for (const sample of data(samples)) {
        const res = await diff(
          config + '/detail?path=' + encodeURIComponent(sample.value),
        );
        assert.equal(
          data(res),
          await fs.readFile(path.join(referenceRoot, sample.value), 'utf8'),
        );
      }
      assert.equal(
        (await diff(config + '/detail?path=sample/absent')).status,
        404,
      );
      assert.equal(JSON.parse((await diff(config + '/old.sh')).body).code, 410);
      const name = 'fixture.txt';
      await fs.writeFile(cfg(name), 'old', { mode: 0o640 });
      await fs.writeFile(cfg('auth.json'), 'fixture-secret');
      await fs.symlink(name, cfg('alias.txt'));
      const detail = await diff(config + '/detail?path=fixture.txt');
      assert.equal(data(detail), 'old');
      nativeResponses.confirm('GET ' + config + '/detail', detail);
      const body = { name: 'alias.txt', content: '配置\nline two\n' };
      const original = await call(node, config + '/save', 'POST', body);
      await fs.writeFile(cfg(name), 'old');
      const result = await call(native, config + '/save', 'POST', body);
      assert.deepEqual(result, original);
      assert.equal(await fs.readFile(cfg(name), 'utf8'), body.content);
      assert.equal(await fs.readlink(cfg('alias.txt')), name);
      assert.equal((await fs.stat(cfg(name))).mode & 0o777, 0o640);
      nativeResponses.confirm('POST ' + config + '/save', result);
      const list = await diff('/panel' + config + '/files');
      assert.ok(data(list).some((x) => x.title === name));
      assert.ok(!data(list).some((x) => x.title === 'auth.json'));
      nativeResponses.confirm('GET ' + config + '/files', list);
      assert.equal(
        data(await diff(config + '/detail?path=does-not-exist')),
        '',
      );
      data(
        await call(native, config + '/save', 'POST', {
          name: 'new.cfg',
          content: '',
        }),
      );
      assert.equal(await fs.readFile(cfg('new.cfg'), 'utf8'), '');
    },
  );

  await t.test(
    'Configuration rejects protected names, escapes and dangling links before any write',
    async () => {
      await fs.symlink('auth.json', cfg('private-alias'));
      await fs.symlink(path.join(dir, 'outside'), cfg('escape'));
      await fs.symlink('missing', cfg('dangling'));
      await fs.writeFile(path.join(dir, 'outside'), 'safe');
      for (const name of [
        '../outside',
        'data/scripts/x',
        'aUth.json',
        'private-alias',
        'escape',
        'dangling',
        'grpc/key',
        'env.sh',
        'env.py',
        'token.json',
      ]) {
        const read = await diff(
          config + '/detail?path=' + encodeURIComponent(name),
        );
        const save = await diff(config + '/save', 'POST', {
          name,
          content: 'discard',
        });
        assert.equal(JSON.parse(read.body).code, 403);
        assert.equal(JSON.parse(save.body).code, 403);
      }
      assert.equal(
        await fs.readFile(path.join(dir, 'outside'), 'utf8'),
        'safe',
      );
      assert.equal(
        await fs.readFile(cfg('auth.json'), 'utf8'),
        'fixture-secret',
      );
      for (const body of [
        {},
        { name: 'test', content: 5 },
        { name: 'test', extra: true },
      ])
        assert.equal((await diff(config + '/save', 'POST', body)).status, 400);
    },
  );

  await t.test(
    'Environment and configuration Open API read scopes, write scopes, protected hooks and revocation',
    async () => {
      const old = await shareStore.getApps();
      const bearer = (key) => ({ authorization: 'Bearer ' + key });
      const header = bearer('data-read');
      const write = bearer('data-write');
      const exp = Math.round(Date.now() / 1000) + 600;
      const apps = [
        ['envs:read', 'configs:read'],
        ['envs', 'configs'],
        ['envs'],
      ].map((scopes, i) => ({
        name: 'data' + i,
        scopes,
        tokens: [
          {
            value: ['data-read', 'data-write', 'data-env'][i],
            expiration: exp,
          },
        ],
      }));
      try {
        await shareStore.updateApps(apps);
        for (const url of [
          '/open/envs',
          '/open/envs/1',
          '/open/configs/files',
          '/open/configs/detail?path=fixture.txt',
        ]) {
          data(await diff(url, 'GET', undefined, header));
        }
        assert.equal(
          (
            await diff(
              '/open/configs/files',
              'GET',
              undefined,
              bearer('data-env'),
            )
          ).status,
          401,
        );
        assert.equal(
          (await diff('/open/envs', 'DELETE', [1], header)).status,
          401,
        );
        assert.equal(
          (await diff('/open/envs/disable', 'PUT', [1], header)).status,
          401,
        );
        assert.equal(
          (
            await diff(
              '/open/configs/save',
              'POST',
              { name: 'data.ini', content: 'x' },
              header,
            )
          ).status,
          401,
        );
        data(await call(native, '/open/envs/disable', 'PUT', [1], write));
        assert.equal(data(await diff(env + '/1')).status, 1);
        data(
          await call(
            native,
            '/open/configs/save',
            'POST',
            { name: 'data.ini', content: 'allowed' },
            write,
          ),
        );
        assert.equal(await fs.readFile(cfg('data.ini'), 'utf8'), 'allowed');
        await fs.writeFile(cfg('config.sh'), 'original');
        await fs.symlink('config.sh', cfg('hook-link'));
        for (const name of [
          'config.sh',
          'hook-link',
          'task_before.sh',
          'TASK_AFTER.SH',
          'extra.sh',
          'task_before.js',
          'task_before.py',
        ]) {
          const res = await diff(
            '/open/configs/save',
            'POST',
            { name, content: 'no' },
            write,
          );
          assert.equal(JSON.parse(res.body).code, 403);
        }
        assert.equal(await fs.readFile(cfg('config.sh'), 'utf8'), 'original');
        await shareStore.updateApps([]);
        assert.equal(
          (await diff('/open/envs', 'GET', undefined, header)).status,
          401,
        );
      } finally {
        await shareStore.updateApps(old);
      }
    },
  );
  await t.test(
    'Environment publication rechecks both session and app revocation after file lock waits',
    async () => {
      const { tmpdir } = require('node:os');
      const { setTimeout: delay } = require('node:timers/promises');
      const previous = await shareStore.getApps();
      const marker = (name) =>
        path.join(
          tmpdir(),
          preload(name)
            .replace(/[<>:"/\\|?*]/g, '_')
            .replace(/^_/, '') + '.ql_lock',
        );
      const first = marker('env.js');
      const blocked = marker('env.sh');
      const original = await diff(env);
      const before = await files();
      for (const panel of [true, false]) {
        const value = 'env-revoked';
        const headers = panel ? auth : { authorization: 'Bearer ' + value };
        if (!panel)
          await shareStore.updateApps([
            {
              name: 'temporary',
              scopes: ['envs'],
              tokens: [
                { value, expiration: Math.floor(Date.now() / 1000) + 600 },
              ],
            },
          ]);
        await fs.mkdir(blocked);
        const write = call(
          native,
          panel ? env : '/open/envs',
          'POST',
          [{ name: 'REVOKED', value: 'discard' }],
          headers,
        );
        try {
          try {
            // Sorted markers guarantee the request passed initial authentication
            // and is waiting at publication, without depending on a fixed sleep.
            for (let i = 0; i < 100; i++) {
              if (await fs.stat(first).catch(() => null)) break;
              await delay(20);
            }
            assert.ok((await fs.stat(first)).isDirectory());
            if (panel) await save({ tokens: {} });
            else await shareStore.updateApps([]);
          } finally {
            await fs.rmdir(blocked);
          }
          const result = await write;
          assert.equal(result.status, 401);
          assert.equal(JSON.parse(result.body).code, 401);
        } finally {
          await save({ tokens: { desktop: [{ value: token }] } });
          await shareStore.updateApps(previous);
        }
        assert.deepEqual(await diff(env), original);
        assert.deepEqual(await files(), before);
        await assert.rejects(fs.stat(first), { code: 'ENOENT' });
      }
    },
  );

  await t.test(
    'Environment task name policy matches the Node allowlist for all reserved controls',
    async () => {
      const policy = await fs.readFile(
        path.join(referenceRoot, 'back/shared/taskEnvName.ts'),
        'utf8',
      );
      // The compact fixture contains transpiled JS at the same path.
      const names = policy
        .split('const reservedNames = new Set([')[1]
        .split(']);')[0]
        .match(/[A-Z_][A-Z0-9_]+/g);
      assert.ok(names.length >= 49);
      const { EnvModel } = require('../../../back/data/env');
      const probes = [
        ...names,
        'QL_URL',
        'ql_client_id',
        'QL_ACCESS_TOKEN',
        'ql_client_secret',
        'ql_custom',
        'file_case',
        'dir_case',
        'LD_case',
        'dyld_case',
        'bash_case',
        'git_config_case',
        'pythoncase',
        'safe_1',
      ];
      await EnvModel.bulkCreate(
        probes.map((name, i) => ({
          name,
          value: 'probe' + i,
          status: 1,
          labels: [],
        })),
      );
      try {
        const list = data(await diff(env + '?searchValue=probe'));
        assert.equal(list.length, probes.length);
        assert.equal(list.filter((row) => !row.securityBlocked).length, 5);
      } finally {
        await sequelize.query("DELETE FROM Envs WHERE value LIKE 'probe%'");
      }
    },
  );
  await t.test(
    'Environment JSON upload accepts exactly 5 MiB and rejects one byte more without side effects',
    async () => {
      const traces = [];
      for (const port of [node, native]) {
        await reset();
        const steps = [];
        for (const shift of [-1, 0, 1]) {
          const raw = JSON.stringify({
            name: 'EDGE',
            value: 'value' + shift,
          }).padEnd(5 * 1024 * 1024 + shift);
          const result = await upload(port, raw);
          assert.equal(result.status, shift <= 0 ? 200 : 500);
          const list = data(await diff(env));
          assert.equal(list.length, shift < 0 ? 1 : 2);
          steps.push({
            result: normalize(JSON.parse(result.body)),
            list: normalize(list),
            content: await files(),
          });
        }
        assert.deepEqual(steps[1].content, steps[2].content);
        traces.push(steps);
      }
      assert.deepEqual(traces[1], traces[0]);
    },
  );
};
