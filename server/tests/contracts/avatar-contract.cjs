const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const http = require('node:http');
const path = require('node:path');
const { setTimeout: delay } = require('node:timers/promises');
const { randomBytes } = require('node:crypto');

module.exports = async (
  t,
  {
    addresses: { node, native },
    save,
    token,
    auth,
    request,
    nativeResponses,
    dir,
    setLang,
    reference,
  },
) => {
  const { sequelize } = require('../../../back/data');
  const { shareStore } = require('../../../back/shared/store');
  const directory = path.join(dir, 'upload');
  await fs.mkdir(directory, { recursive: true });
  const avatar = '/api/user/avatar';
  const boundary = randomBytes(16).toString('hex');
  const headers = {
    ...auth,
    'content-type': 'multipart/form-data; boundary=' + boundary,
  };
  const bytes = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10, 0, 255, 32, 56]);
  const end = Buffer.from('--' + boundary + '--\r\n');
  const part = (
    ext = 'png',
    type = 'image/png',
    data = bytes,
    field = 'avatar',
  ) =>
    Buffer.concat([
      Buffer.from(
        '--' +
          boundary +
          '\r\nContent-Disposition: form-data; name="' +
          field +
          '"; filename="example.' +
          ext +
          '"\r\nContent-Type: ' +
          type +
          '\r\n\r\n',
      ),
      data,
      Buffer.from('\r\n'),
    ]);
  const put = (port, parts, url = avatar) =>
    request(port, url, 'PUT', headers, Buffer.concat([...parts, end]));
  const files = async () => (await fs.readdir(directory)).sort();
  const snapshot = async () => {
    const [rows] = await sequelize.query(
      "SELECT info FROM Auths WHERE type='authConfig'",
    );
    return {
      active: await shareStore.getAuthInfo(),
      recovery: JSON.parse(rows[0].info),
      files: await files(),
    };
  };
  const read = (port, url, method = 'GET', headers = {}) =>
    new Promise((resolve, reject) => {
      const req = http.request(
        { host: '127.0.0.1', port, path: url, method, headers },
        (res) => {
          const chunks = [];
          res.on('data', (c) => chunks.push(c));
          res.on('error', reject);
          res.on('end', () => {
            const fields = {};
            for (const key of [
              'content-type',
              'content-length',
              'content-range',
              'x-content-type-options',
              'content-security-policy',
              'etag',
              'last-modified',
              'cache-control',
              'accept-ranges',
              'access-control-allow-origin',
            ])
              fields[key] = res.headers[key];
            resolve({
              status: res.statusCode,
              fields,
              body: Buffer.concat(chunks),
            });
          });
        },
      );
      req.on('error', reject);
      req.setTimeout(8000, () =>
        req.destroy(new Error('static read timed out')),
      );
      req.end();
    });
  await save({ token });
  try {
    await t.test(
      'avatar names, both account stores and public static reads survive switching listeners',
      async () => {
        for (const [ext, type] of [
          ['png', 'image/png'],
          ['jpg', 'image/jpeg'],
          ['jpeg', 'image/jpeg'],
          ['gif', 'image/gif'],
          ['webp', 'image/webp'],
          ['avif', 'image/avif'],
          ['PNG', 'image/png'],
        ]) {
          const lang = ext === 'jpeg' ? 'en' : 'zh';
          await setLang(lang);
          await reference.language(lang);
          for (const port of [node, native]) {
            const res = await put(
              port,
              [part(ext, type)],
              ext === 'jpg' ? '/panel' + avatar : avatar,
            );
            assert.equal(res.status, 200, ext + ' ' + res.body);
            const result = JSON.parse(res.body);
            const name = result.data;
            assert.equal(
              result.message,
              lang === 'zh' ? '更新成功' : 'Update successful',
            );
            assert.match(
              name,
              /^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}\.[a-zA-Z]+$/,
            );
            assert.equal(path.extname(name), '.' + ext);
            const { active, recovery } = await snapshot();
            assert.equal(active.avatar, name);
            assert.equal(recovery.avatar, name);
            assert.deepEqual(
              await fs.readFile(path.join(directory, name)),
              bytes,
            );
            const url = (ext === 'PNG' ? '/panel' : '') + '/api/static/' + name;
            // Include sub-ms differences that can round across a second.
            if (ext === 'gif' || ext === 'webp') {
              const time = 1700000000 + (ext === 'gif' ? 0.9998 : 0.0002);
              await fs.utimes(path.join(directory, name), time, time);
            }
            const expected = await read(node, url);
            assert.equal(expected.status, 200);
            assert.equal(
              expected.fields['content-type'],
              ext === 'avif' ? 'application/octet-stream' : type,
            );
            assert.equal(expected.fields['x-content-type-options'], 'nosniff');
            assert.equal(
              expected.fields['content-security-policy'],
              "sandbox; default-src 'none'",
            );
            assert.deepEqual(expected.body, bytes);
            assert.deepEqual(await read(native, url), expected);
            for (const other of [node, native]) {
              const profile = await request(other, '/api/user', 'GET', auth);
              assert.equal(JSON.parse(profile.body).data.avatar, name);
            }
            if (ext === 'png') {
              for (const [method, h, status] of [
                ['HEAD', {}, 200],
                ['GET', { 'if-none-match': expected.fields.etag }, 304],
                [
                  'GET',
                  { 'if-modified-since': expected.fields['last-modified'] },
                  304,
                ],
                ['GET', { range: 'bytes=2-6' }, 206],
                ['GET', { range: 'bytes=-4' }, 206],
              ]) {
                const response = await read(node, url, method, h);
                assert.equal(response.status, status);
                assert.deepEqual(await read(native, url, method, h), response);
              }
            }
            if (port === native) nativeResponses.confirm('PUT ' + avatar, res);
          }
        }
      },
    );
    await t.test(
      'both listeners accept the exact 5 MiB Multer limit',
      async () => {
        const data = Buffer.alloc(5 * 1024 * 1024, 42);
        for (const port of [node, native]) {
          const res = await put(port, [part('png', 'image/png', data)]);
          assert.equal(res.status, 200);
          const name = JSON.parse(res.body).data;
          const state = await snapshot();
          assert.equal(state.active.avatar, name);
          assert.equal(state.recovery.avatar, name);
          assert.deepEqual(await fs.readFile(path.join(directory, name)), data);
        }
      },
    );
    await t.test(
      'invalid and oversized avatars preserve files and account',
      async () => {
        const before = await snapshot();
        for (const parts of [
          [],
          [part('png', 'image/jpeg')],
          [part('svg', 'image/svg+xml')],
          [part('png', 'image/png', bytes, 'other')],
          [part(), part()],
          [part('png', 'image/png', Buffer.alloc(5 * 1024 * 1024 + 1))],
        ]) {
          const original = await put(node, parts);
          assert.equal(original.status, 500);
          assert.deepEqual(await put(native, parts), original);
          assert.deepEqual(await snapshot(), before);
        }
        for (const h of [auth, {}]) {
          const url = '/api/static/missing.png';
          assert.deepEqual(
            await request(native, url, 'GET', h),
            await request(node, url, 'GET', h),
          );
        }
        const link = path.join(directory, 'link.png');
        await fs.symlink(path.join(dir, 'db', 'keyv.sqlite'), link);
        try {
          assert.equal(
            (await request(native, '/api/static/link.png', 'GET', auth)).status,
            404,
          );
        } finally {
          await fs.unlink(link);
        }
      },
    );
    await t.test(
      'failed avatar transaction removes staging file and rolls back the live account and recovery copy',
      async () => {
        const before = await snapshot();
        await sequelize.query(
          "CREATE TRIGGER reject_avatar BEFORE UPDATE OF info ON Auths WHEN NEW.type='authConfig' BEGIN SELECT RAISE(ABORT,'fixture'); END",
        );
        try {
          assert.equal((await put(native, [part()])).status, 500);
          assert.deepEqual(await snapshot(), before);
        } finally {
          await sequelize.query('DROP TRIGGER reject_avatar');
        }
      },
    );
    await t.test(
      'a revoked session cannot publish an upload in progress',
      async () => {
        const before = await files();
        let revoked;
        const req = http.request({
          host: '127.0.0.1',
          port: native,
          path: avatar,
          method: 'PUT',
          headers,
        });
        const result = new Promise((resolve, reject) => {
          req.on('error', reject);
          req.on('response', (res) => {
            res.resume();
            resolve(res.statusCode);
          });
        });
        req.setTimeout(8000, () => req.destroy(new Error('upload timed out')));
        req.write(part('png', 'image/png', Buffer.alloc(65536)));
        try {
          for (
            let i = 0;
            i < 100 && (await files()).length === before.length;
            i++
          )
            await delay(10);
          assert.equal((await files()).length, before.length + 1);
          await save({});
          revoked = await shareStore.getAuthInfo();
        } finally {
          req.end(end);
        }
        assert.equal(await result, 401);
        assert.deepEqual(await files(), before);
        assert.deepEqual(await shareStore.getAuthInfo(), revoked);
      },
    );
  } finally {
    await save({ token });
    await setLang('zh');
    await reference.language('zh');
  }
};
