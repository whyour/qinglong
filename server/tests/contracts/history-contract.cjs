const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const { createHash, randomUUID } = require('node:crypto');
const { brotliDecompressSync } = require('node:zlib');
const os = require('node:os');
const path = require('node:path');
const { setTimeout: sleep } = require('node:timers/promises');

const sha = (value) => createHash('sha256').update(value).digest('hex');

module.exports = async function scriptHistory(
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
  },
) {
  const { shareStore } = require('../../../back/shared/store');
  const root = path.join(dir, 'scripts');
  const file = (name) => path.join(root, name);
  const archive = (name) => path.join(dir, 'script-history', sha(name) + '.br');
  const api = '/api/scripts';
  const history = api + '/history';
  const restore = history + '/restore';
  const { node, native } = addresses;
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
  const diff = async (url, method = 'GET', body, headers) => {
    const [left, right] = await Promise.all(
      [node, native].map((port) => call(port, url, method, body, headers)),
    );
    assert.deepEqual(
      right,
      left,
      method +
        ' ' +
        url +
        ' ' +
        right.body.slice(0, 180) +
        ' vs ' +
        left.body.slice(0, 180),
    );
    return right;
  };
  const data = (res) => {
    assert.equal(res.status, 200, res.body.slice(0, 180));
    const parsed = JSON.parse(res.body);
    assert.equal(parsed.code, 200);
    return parsed.data;
  };
  const list = async (name) =>
    data(await diff(history + '?filename=' + encodeURIComponent(name)));
  const put = (port, filename, content, extra = {}) =>
    call(port, api, 'PUT', { filename, content, ...extra });
  const read = (name) => fs.readFile(file(name), 'utf8');
  const missing = async (name) =>
    assert.rejects(fs.stat(file(name)), { code: 'ENOENT' });
  await save({ tokens: { desktop: [{ value: token }] } });
  await fs.mkdir(path.join(dir, 'bak'), { recursive: true });
  await t.test(
    'Script creation, directory, rename, deletion and binary upload preserve the file effects',
    async () => {
      const bytes = Buffer.from([0, 255, 1, 10, 128]);
      const boundary = 'ql-' + randomUUID();
      const raw = Buffer.concat([
        Buffer.from(
          '--' +
            boundary +
            '\r\nContent-Disposition: form-data; name="file"; filename="upload.bin"\r\nContent-Type: application/octet-stream\r\n\r\n',
        ),
        bytes,
        Buffer.from(
          '\r\n--' +
            boundary +
            '\r\nContent-Disposition: form-data; name="filename"\r\n\r\nblob.bin\r\n--' +
            boundary +
            '\r\nContent-Disposition: form-data; name="path"\r\n\r\nupload\r\n--' +
            boundary +
            '--\r\n',
        ),
      ]);
      const exercise = async (port) => {
        const results = [];
        results.push(
          await call(port, api, 'POST', {
            filename: 'folder',
            directory: 'upload/nested',
          }),
        );
        assert.ok((await fs.stat(file('upload/nested'))).isDirectory());
        results.push(
          await request(
            port,
            api,
            'POST',
            {
              ...auth,
              'content-type': 'multipart/form-data; boundary=' + boundary,
            },
            raw,
          ),
        );
        assert.deepEqual(await fs.readFile(file('upload/blob.bin')), bytes);
        results.push(
          await call(port, api + '/', 'POST', {
            path: 'upload',
            filename: 'nested/测试.js',
            content: 'hello',
          }),
        );
        assert.equal(await read('upload/nested/测试.js'), 'hello');
        results.push(
          await call(port, api + '/rename', 'PUT', {
            path: 'upload/nested',
            filename: '测试.js',
            newFilename: 'ok.js',
          }),
        );
        await missing('upload/nested/测试.js');
        assert.equal(await read('upload/nested/ok.js'), 'hello');
        results.push(
          await call(port, api, 'DELETE', {
            filename: 'upload',
            type: 'directory',
          }),
        );
        await missing('upload');
        results.forEach(data);
        return results;
      };
      const expected = await exercise(node);
      const actual = await exercise(native);
      assert.deepEqual(actual, expected);
      nativeResponses.confirm('POST ' + api, actual[1]);
      nativeResponses.confirm('PUT ' + api + '/rename', actual[3]);
      nativeResponses.confirm('DELETE ' + api, actual[4]);
    },
  );

  await t.test(
    'Script Node and Rust exchange Brotli versions, metadata, preview and restore',
    async () => {
      const name = 'edits/版本.js';
      await fs.mkdir(file('edits'));
      const seed = '// 初始\n';
      await fs.writeFile(file(name), seed, { mode: 0o751 });
      const query = '?path=edits&filename=' + encodeURIComponent('版本.js');
      const initial = await list(name);
      assert.deepEqual(initial, {
        versions: [],
        currentHash: sha(seed),
        limit: 20,
      });
      const first = await put(node, name, 'second');
      assert.equal(data(first).historyRecorded, true);
      const result = await diff(history + query);
      const v = data(result).versions[0];
      assert.equal(v.hash, sha(seed));
      assert.equal(v.size, Buffer.byteLength(seed));
      assert.equal(v.source, 'baseline');
      nativeResponses.confirm('GET ' + history, result);
      const second = await put(native, name, 'third');
      assert.deepEqual(data(second), { ...data(first), content: 'third' });
      assert.equal(await read(name), 'third');
      assert.equal((await fs.stat(file(name))).mode & 0o777, 0o751);
      const versions = (await list(name)).versions;
      assert.deepEqual(
        versions.map((x) => x.source),
        ['save', 'baseline'],
      );
      nativeResponses.confirm('PUT ' + api, second);
      const preview = await diff(
        history + '/detail' + query + '&id=' + versions[0].id,
      );
      assert.equal(data(preview).version.content, 'second');
      assert.equal(data(preview).current, 'third');
      nativeResponses.confirm('GET ' + history + '/detail', preview);
      const restoreBody = {
        filename: name,
        id: v.id,
        expectedHash: sha('third'),
      };
      const restored = await call(native, restore, 'PUT', restoreBody);
      assert.equal(data(restored).content, seed);
      assert.equal(await read(name), seed);
      assert.equal((await list(name)).versions.at(-1).identical, true);
      nativeResponses.confirm('PUT ' + restore, restored);
      assert.equal((await diff(restore, 'PUT', restoreBody)).status, 409);
      const again = await call(node, restore, 'PUT', {
        ...restoreBody,
        expectedHash: sha(seed),
        id: versions[0].id,
      });
      assert.equal(data(again).content, 'second');
      assert.equal((await list(name)).versions[0].source, 'restore');
      await fs.writeFile(file(name), 'external');
      data(await put(native, name, ''));
      assert.equal((await list(name)).versions[0].source, 'external');
      const before = await fs.readFile(archive(name));
      assert.equal(
        data(await diff(api, 'PUT', { filename: name, content: '' })).changed,
        false,
      );
      assert.deepEqual(await fs.readFile(archive(name)), before);
      for (let i = 0; i < 22; i++)
        data(await put(i % 2 ? node : native, name, String(i)));
      const kept = (await list(name)).versions;
      assert.equal(kept.length, 20);
      assert.equal(kept[0].hash, sha('20'));
      assert.equal(kept.at(-1).hash, sha('1'));
      assert.equal(
        (await diff(history + '/detail' + query + '&id=' + v.id)).status,
        404,
      );
      const packed = JSON.parse(
        brotliDecompressSync(await fs.readFile(archive(name))),
      );
      assert.equal(packed.path, name);
      assert.equal(packed.head.hash, sha('21'));
    },
  );

  await t.test(
    'Script history validation, missing files, corrupt archives and localized failures',
    async () => {
      const filename = 'bad-history.js';
      await fs.writeFile(file(filename), 'first');
      data(await put(native, filename, 'next'));
      await fs.writeFile(archive(filename), 'invalid');
      for (const lang of ['en', 'zh']) {
        await setLang(lang);
        await reference.language(lang);
        for (const [query, status] of [
          ['', 400],
          ['?filename=missing.js', 404],
          ['?filename=..', 403],
          ['?filename=edits', 400],
          ['?filename=' + filename, 500],
          ['/detail?filename=missing.js&id=no', 400],
        ]) {
          assert.equal((await diff(history + query)).status, status);
        }
        assert.equal(
          (await diff(api, 'PUT', { filename, content: 'try' })).status,
          500,
        );
        assert.equal(await read(filename), 'next');
        assert.equal(await fs.readFile(archive(filename), 'utf8'), 'invalid');
      }
      const id = randomUUID();
      for (const body of [
        { filename, id },
        { filename, id: 'bad' },
        { filename, id, expectedHash: '0' },
        { filename, id, expectedHash: 'no' },
        { filename, id, expectedHash: sha('next'), extra: true },
      ]) {
        assert.equal((await diff(restore, 'PUT', body)).status, 400);
      }
      for (const body of [
        { filename },
        { filename, content: 'x', skipHistory: 'no' },
        { filename, content: 'x', skipHistory: true },
      ]) {
        assert.equal((await diff(api, 'PUT', body)).status, 400);
      }
    },
  );

  await t.test(
    'Script oversized and binary files require matching hashes for an explicit bypass',
    async () => {
      for (const content of [
        Buffer.alloc(1024 * 1024 + 1, 65),
        Buffer.from([255, 0, 65]),
      ]) {
        const filename = 'large.js';
        await fs.writeFile(file(filename), content);
        assert.equal(
          (await diff(history + '?filename=' + filename)).status,
          413,
        );
        const result = await diff(api, 'PUT', { filename, content: 'small' });
        assert.equal(result.status, 413);
        assert.equal(JSON.parse(result.body).currentHash, sha(content));
        assert.equal(JSON.parse(result.body).historyUnavailable, true);
        assert.equal(
          (
            await diff(api, 'PUT', {
              filename,
              content: 'x',
              skipHistory: true,
              expectedHash: sha('stale'),
            })
          ).status,
          409,
        );
        assert.deepEqual(await fs.readFile(file(filename)), content);
        const opts = { skipHistory: true, expectedHash: sha(content) };
        const expected = await put(node, filename, 'small', opts);
        await fs.writeFile(file(filename), content);
        const actual = await put(native, filename, 'small', opts);
        assert.deepEqual(actual, expected);
        assert.equal(data(actual).historyRecorded, false);
        assert.equal(await read(filename), 'small');
        await assert.rejects(fs.stat(archive(filename)), { code: 'ENOENT' });
      }
    },
  );

  await t.test(
    'Script save-as keeps source backups, destination history and same-file aliases',
    async () => {
      for (const port of [node, native]) {
        const originFilename = 'source-' + port + '.js';
        const filename = 'dest-' + port + '.js';
        const alias = 'alias-' + port + '.js';
        await fs.writeFile(file(originFilename), 'source');
        await fs.writeFile(file(filename), 'old');
        data(
          await call(port, api, 'POST', {
            filename,
            originFilename,
            content: 'new',
          }),
        );
        assert.equal(await read(filename), 'new');
        await missing(originFilename);
        assert.equal(
          await fs.readFile(path.join(dir, 'bak', originFilename), 'utf8'),
          'source',
        );
        assert.equal((await list(filename)).versions[0].hash, sha('old'));
        await fs.symlink(filename, file(alias));
        data(
          await call(port, api, 'POST', {
            filename: alias,
            originFilename: filename,
            content: 'alias',
          }),
        );
        assert.equal(await read(filename), 'alias');
        assert.equal(await fs.readlink(file(alias)), filename);
        assert.equal((await list(alias)).versions[0].hash, sha('new'));
        await fs.writeFile(file(originFilename), 'keep');
        await fs.writeFile(archive(filename), 'broken');
        assert.equal(
          (
            await call(port, api, 'POST', {
              filename,
              originFilename,
              content: 'uncommitted',
            })
          ).status,
          500,
        );
        assert.equal(await read(originFilename), 'keep');
        assert.equal(await read(filename), 'alias');
      }
    },
  );

  await t.test(
    'Script writes respect symlink boundaries, panel configuration and Open API scopes',
    async () => {
      const outside = path.join(dir, 'outside.txt');
      await fs.writeFile(outside, 'safe');
      await fs.symlink(outside, file('outside-link'));
      for (const filename of ['outside-link', '../outside.txt']) {
        for (const method of ['POST', 'PUT', 'DELETE']) {
          const res = await diff(
            api,
            method,
            method === 'DELETE' ? { filename } : { filename, content: 'no' },
          );
          assert.equal(JSON.parse(res.body).code, 403);
        }
      }
      assert.equal(await fs.readFile(outside, 'utf8'), 'safe');
      const config = path.join(dir, 'config');
      const body = { filename: 'example.sh', path: config, content: 'ok' };
      for (const port of [node, native]) {
        data(await call(port, api, 'POST', body));
        assert.equal(
          await fs.readFile(path.join(config, body.filename), 'utf8'),
          'ok',
        );
        await fs.unlink(path.join(config, body.filename));
      }
      for (const filename of ['auth.json', 'ENV.JS', 'grpc/key']) {
        assert.equal(
          JSON.parse((await diff(api, 'POST', { ...body, filename })).body)
            .code,
          403,
        );
      }
      const previous = await shareStore.getApps();
      const exp = Math.floor(Date.now() / 1000) + 3600;
      const bearer = { authorization: 'Bearer history-read' };
      const write = { authorization: 'Bearer history-write' };
      const filename = 'scope.js';
      await fs.writeFile(file(filename), 'safe');
      try {
        await shareStore.updateApps(
          ['scripts:read', 'scripts'].map((scope, i) => ({
            name: 'history-' + i,
            scopes: [scope],
            tokens: [
              { value: i ? 'history-write' : 'history-read', expiration: exp },
            ],
          })),
        );
        assert.equal(
          data(
            await diff(
              '/open/scripts/history?filename=scope.js',
              'GET',
              undefined,
              bearer,
            ),
          ).currentHash,
          sha('safe'),
        );
        for (const [url, method, params] of [
          ['', 'PUT', { filename, content: 'no' }],
          ['', 'DELETE', { filename }],
          ['/rename', 'PUT', { filename, newFilename: 'new.js' }],
          [
            '/history/restore',
            'PUT',
            { filename, id: randomUUID(), expectedHash: sha('safe') },
          ],
        ]) {
          const res = await diff('/open/scripts' + url, method, params, bearer);
          assert.notEqual(JSON.parse(res.body).code, 200);
        }
        assert.equal(await read(filename), 'safe');
        assert.equal(
          JSON.parse((await diff('/open/scripts', 'POST', body, write)).body)
            .code,
          403,
        );
        assert.equal(
          data(
            await call(
              native,
              '/open/scripts',
              'PUT',
              { filename, content: 'written' },
              write,
            ),
          ).historyRecorded,
          true,
        );
        assert.equal(await read(filename), 'written');
        assert.equal((await list(filename)).versions[0].hash, sha('safe'));
      } finally {
        await shareStore.updateApps(previous);
      }
    },
  );

  await t.test(
    'Script save-as stops if a shell replaces the source or destination after backup',
    async () => {
      for (const side of ['source', 'destination']) {
        const originFilename = 'before-' + side + '.sh';
        const filename = 'after-' + side + '.sh';
        await fs.writeFile(file(originFilename), 'original');
        await fs.writeFile(file(filename), 'destination');
        const lock = path.join(dir, 'script-history.lock');
        await fs.mkdir(lock);
        const pending = call(native, api, 'POST', {
          originFilename,
          filename,
          content: 'new',
        });
        try {
          const backup = path.join(dir, 'bak', originFilename);
          for (let i = 0; i < 100; i++) {
            if (await fs.stat(backup).catch(() => null)) break;
            await sleep(20);
          }
          assert.equal(await fs.readFile(backup, 'utf8'), 'original');
          const changed = side === 'source' ? originFilename : filename;
          await fs.writeFile(file('replacement'), 'external');
          await fs.rename(file('replacement'), file(changed));
        } finally {
          await fs.rmdir(lock);
        }
        assert.equal((await pending).status, 409);
        assert.equal(
          await read(originFilename),
          side === 'source' ? 'external' : 'original',
        );
        assert.equal(
          await read(filename),
          side === 'source' ? 'destination' : 'external',
        );
        await assert.rejects(fs.stat(archive(filename)), { code: 'ENOENT' });
      }
    },
  );

  await t.test(
    'Script mixed writers honor both Node locks and serialize a conflicting edit',
    async () => {
      const filename = 'race.js';
      await fs.writeFile(file(filename), 'old');
      const marker = path.join(
        os.tmpdir(),
        file(filename)
          .replace(/[<>:"/\\|?*]/g, '_')
          .replace(/^_/, '') + '.ql_lock',
      );
      for (const lock of [marker, path.join(dir, 'script-history.lock')]) {
        await fs.mkdir(lock);
        const before = await read(filename);
        const pending = put(native, filename, before + '!');
        try {
          await sleep(150);
          assert.equal(await read(filename), before);
        } finally {
          await fs.rmdir(lock);
        }
        assert.equal(data(await pending).changed, true);
      }
      const expectedHash = sha(await read(filename));
      const results = await Promise.all(
        [node, native].map((port, i) =>
          put(port, filename, 'winner' + i, {
            expectedHash,
            skipHistory: true,
          }),
        ),
      );
      assert.deepEqual(results.map((x) => x.status).sort(), [200, 409]);
      const winner = results.findIndex((x) => x.status === 200);
      assert.equal(await read(filename), 'winner' + winner);
      const saved = await list(filename);
      assert.equal(saved.currentHash, sha('winner' + winner));
      assert.deepEqual(
        saved.versions.map((v) => v.hash),
        ['old!!', 'old!', 'old'].map(sha),
      );
      await assert.rejects(fs.stat(marker), { code: 'ENOENT' });
    },
  );
};
