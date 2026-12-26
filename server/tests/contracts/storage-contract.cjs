const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const path = require('node:path');
const { setTimeout: sleep } = require('node:timers/promises');
module.exports = async function storageContract(
  t,
  {
    addresses: { node, native },
    request,
    token,
    auth,
    save,
    dir,
    nativeResponses,
    reference,
    sequelize,
  },
) {
  const { shareStore } = require('../../../back/shared/store');
  const {
    RunningInstanceModel,
  } = require('../../../back/data/runningInstance');
  const { CrontabStatModel } = require('../../../back/data/cronStats');
  const { SystemModel } = require('../../../back/data/system');
  require('../../../back/data/cron');
  require('../../../back/data/env');
  await sequelize.sync();
  await require('../../../back/data/schemaMigrations').migrateSchema(sequelize);
  await save({ tokens: { desktop: [{ value: token }] } });
  const logs = '/api/logs';
  const storage = '/api/system/storage-retention';
  const f = (...parts) => path.join(dir, 'log', ...parts);
  const cache = (...parts) => path.join(dir, 'dep_cache', ...parts);
  const base = { runningInstanceRetentionDays: 7, cronStatRetentionDays: 30 };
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
        b.body.slice(0, 200) +
        ' vs ' +
        a.body.slice(0, 200),
    );
    return b;
  };
  const ok = (key, r) => {
    nativeResponses.confirm(key, r);
    return JSON.parse(r.body);
  };
  const header = (value) => ({ authorization: 'Bearer ' + value });
  await t.test(
    'Health checks real mTLS scheduler availability and stable process identity',
    async () => {
      let id;
      const check = async (status) => {
        await sleep(130);
        const [original, result] = await Promise.all(
          [node, native].map((p) => request(p, '/panel/api/health', 'GET')),
        );
        const a = JSON.parse(original.body),
          b = JSON.parse(result.body);
        assert.equal(original.status, status);
        assert.equal(result.status, status, JSON.stringify(b.data?.services));
        assert.equal(b.code, a.code);
        assert.deepEqual(b.data.services, a.data.services);
        assert.equal(b.data.status, a.data.status);
        assert.equal(b.data.services.http, true);
        assert.equal(b.data.services.grpc, status === 200);
        assert.match(b.data.build.instanceId, /^[0-9a-f-]{36}$/);
        assert.match(b.data.build.backendSha256, /^[0-9a-f]{64}$/);
        assert.equal(b.data.build.parentPid, process.pid);
        assert.ok(Number.isInteger(b.data.metrics.uptime));
        assert.ok(
          b.data.metrics.memory.used > 0 &&
            b.data.metrics.memory.total >= b.data.metrics.memory.used,
        );
        id ??= b.data.build.instanceId;
        assert.equal(b.data.build.instanceId, id);
        if (status === 200) ok('GET /api/health', result);
        else nativeResponses.record('GET /api/health', result);
      };
      await check(503);
      try {
        await reference.scheduler('start');
        await check(200);
        await reference.scheduler('stop');
        await check(503);
        await reference.scheduler('start');
        await check(200);
      } finally {
        await reference.scheduler('stop');
      }
    },
  );
  const filename = '青龙.log',
    parent = 'log-fixture';
  const log = f(parent, filename);
  const detail =
    logs + '/detail?path=' + parent + '&file=' + encodeURIComponent(filename);
  await fs.mkdir(f(parent));
  await fs.mkdir(f('.tmp'), { recursive: true });
  await fs.writeFile(f('.tmp', 'hidden'), 'hidden');
  await fs.writeFile(log, '\x1b[32m青龙🙂\x1b[0m\nsecond line\n');
  await RunningInstanceModel.create({
    cron_id: 8001,
    started_at: Math.floor(Date.now() / 1000),
    log_path: parent + '/' + filename,
    status: 0,
  });
  await t.test(
    'Logs legacy tree, newest-first pages and version invalidation',
    async () => {
      for (let i = 0; i < 58; i++)
        await fs.writeFile(f(parent, String(i).padStart(3, '0') + '.log'), 'x');
      const tree = ok('GET /api/logs', await diff(logs + '/'));
      assert.ok(tree.data.some((x) => x.title === parent));
      assert.ok(!tree.data.some((x) => x.title === '.tmp'));
      const page = logs + '/entries?path=' + parent;
      const first = ok('GET /api/logs/entries', await diff(page));
      assert.equal(first.data.length, 50);
      assert.equal(first.data[0].title, filename);
      const next = JSON.parse(
        (await diff(page + '&after=' + encodeURIComponent(first.next))).body,
      );
      assert.equal(next.data.length, 9);
      assert.equal(next.next, null);
      const current = async () =>
        ok(
          'POST /api/logs/entries/check',
          await diff(logs + '/entries/check', 'POST', first.versions),
        ).current;
      assert.equal(await current(), true);
      await fs.writeFile(f(parent, 'new.log'), 'n');
      assert.equal(await current(), false);
      await diff(logs + '/entries?search=log-fixture');
      assert.equal(JSON.parse((await diff(logs + '/legacy')).body).code, 410);
    },
  );
  await t.test(
    'Logs cross-runtime cursors, ANSI, UTF-8 append, truncation and rotation',
    async () => {
      const read = async (q) =>
        ok('GET /api/logs/detail', await diff(detail + q));
      const initial = await read('');
      assert.equal(initial.logStatus, 'running');
      assert.equal(initial.data, '青龙🙂\nsecond line\n');
      await read('&tail=true&limit=11');
      await read('&offset=6&limit=4');
      const eof = await read('&follow=true');
      assert.ok(eof.data.includes('\x1b'));
      const resume = (r) =>
        '&follow=true&offset=' + r.nextOffset + '&cursor=' + r.cursor;
      assert.equal((await read(resume(eof))).data, '');
      const bytes = Buffer.from('🚀');
      await fs.appendFile(log, bytes.subarray(0, 2));
      const partial = JSON.parse((await call(node, detail + resume(eof))).body);
      assert.equal(partial.nextOffset, eof.nextOffset);
      await fs.appendFile(log, bytes.subarray(2));
      const appended = await read(resume(partial));
      assert.equal(appended.data, '🚀');
      assert.equal(
        JSON.parse((await call(node, detail + resume(appended))).body).reset,
        false,
      );
      await fs.writeFile(log, 'A'.repeat(appended.total));
      assert.equal((await read(resume(appended))).reset, true);
      const after = await read('&follow=true');
      await fs.rename(log, log + '.old');
      await fs.writeFile(log, 'A'.repeat(after.total));
      assert.equal((await read(resume(after))).reset, true);
      await fs.truncate(log, 3);
      assert.equal((await read(resume(after))).reset, true);
      assert.equal(
        (await read('&follow=true&offset=1&cursor=0.' + '0'.repeat(64))).reset,
        true,
      );
      await diff(logs + '/detail?file=missing');
      for (const q of [
        '&offset=-1',
        '&limit=1048577',
        '&cursor=broken',
        '&tail=oops',
      ])
        assert.equal((await diff(detail + q)).status, 400);
    },
  );
  await t.test(
    'Logs downloads preserve attachment bytes, range and rate headers',
    async () => {
      const bytes = Buffer.alloc(70000, 0xf3);
      await fs.writeFile(log, bytes);
      for (const range of [undefined, 'bytes=65531-65557', 'bytes=-13']) {
        const get = async (port) => {
          const r = await fetch(
            'http://127.0.0.1:' + port + '/panel/api/logs/download',
            {
              method: 'POST',
              headers: {
                ...auth,
                'content-type': 'application/json',
                ...(range ? { range } : {}),
              },
              body: JSON.stringify({ path: parent, filename }),
              signal: AbortSignal.timeout(6000),
            },
          );
          return {
            status: r.status,
            headers: Object.fromEntries(
              [
                'content-type',
                'content-length',
                'content-disposition',
                'content-range',
                'accept-ranges',
                'etag',
                'last-modified',
                'x-ratelimit-limit',
              ].map((k) => [k, r.headers.get(k)]),
            ),
            body: Buffer.from(await r.arrayBuffer()),
          };
        };
        const [a, b] = await Promise.all([node, native].map(get));
        assert.deepEqual(b.headers, a.headers);
        assert.equal(b.headers['x-ratelimit-limit'], '600');
        assert.equal(b.status, range ? 206 : 200);
        assert.ok(b.body.equals(a.body));
        if (!range)
          nativeResponses.confirmBinary('POST /api/logs/download', b, bytes);
      }
    },
  );
  await t.test(
    'Logs blocked subtrees, escaping aliases and recursive removal',
    async () => {
      await fs.symlink(dir, f('outside'));
      await fs.symlink(f('.tmp'), f('hidden-link'));
      for (const p of ['..', '.tmp', '.TMP', 'outside', 'hidden-link']) {
        for (const [url, m, b] of [
          [logs + '/detail?file=hidden&path=' + p, 'GET'],
          [logs + '/download', 'POST', { filename: 'hidden', path: p }],
          [logs, 'DELETE', { filename: 'hidden', path: p }],
        ]) {
          assert.equal(JSON.parse((await diff(url, m, b)).body).code, 403);
        }
      }
      assert.equal(await fs.readFile(f('.tmp', 'hidden'), 'utf8'), 'hidden');
      let original;
      for (const port of [node, native]) {
        await fs.mkdir(f('remove-dir'));
        await fs.writeFile(f('remove-dir', 'test'), 'x');
        const result = await call(port, logs, 'DELETE', {
          filename: 'remove-dir',
          path: '',
          type: 'directory',
        });
        await assert.rejects(fs.stat(f('remove-dir')), { code: 'ENOENT' });
        if (port === node) original = result;
        else {
          assert.deepEqual(result, original);
          ok('DELETE /api/logs', result);
        }
      }
    },
  );

  await t.test(
    'Storage policy merges without losing settings and validates before mutation',
    async () => {
      const row = await SystemModel.create({
        type: 'systemConfig',
        info: { keep: 'untouched' },
      });
      const values = { ...base, cronStatRetentionDays: '30' };
      let a;
      for (const port of [node, native]) {
        await row.update({ info: { keep: 'untouched' } });
        const r = await call(port, storage + '/config', 'PUT', values);
        assert.deepEqual((await row.reload()).info, {
          keep: 'untouched',
          ...base,
        });
        if (port === node) a = r;
        else {
          assert.deepEqual(r, a);
          ok('PUT ' + storage + '/config', r);
        }
      }
      for (const [path, value] of [
        ['config', { ...base, cronStatRetentionDays: 3651 }],
        ['config', { ...base, runningInstanceRetentionDays: -1 }],
        ['config', { ...base, other: 1 }],
        ['preview', { ...base, dependenceCacheTypes: ['node', 'node'] }],
        ['preview', { ...base, dependenceCacheTypes: ['../log'] }],
        ['preview', { ...base, compactDatabase: 'yes' }],
        ['cleanup', base],
        ['cleanup', { ...base, confirmation: 'clean' }],
      ]) {
        assert.equal(
          (
            await diff(
              storage + '/' + path,
              path === 'config' ? 'PUT' : 'POST',
              value,
            )
          ).status,
          400,
        );
      }
      await row.destroy();
    },
  );
  await t.test(
    'Storage and logs enforce read-only and built-in system application scopes',
    async () => {
      const old = (await shareStore.getApps()) || [];
      try {
        const apps = [
          ['read', 'logs:read'],
          ['other', 'system'],
          ['system', 'system'],
          ['ordinary', 'system:read'],
        ].map(([name, scope]) => ({
          name,
          scopes: [scope],
          tokens: [
            {
              value: 'storage-' + name,
              expiration: Math.ceil(Date.now() / 1000) + 3600,
            },
          ],
        }));
        await shareStore.updateApps(apps);
        const read = header('storage-read');
        const versions = JSON.parse(
          (await diff('/open/logs/entries', 'GET', undefined, read)).body,
        ).versions;
        assert.equal(
          (await diff('/open/logs/entries/check', 'POST', versions, read))
            .status,
          200,
        );
        assert.equal(
          (await diff('/open/logs', 'DELETE', { filename: 'never' }, read))
            .status,
          401,
        );
        for (const name of ['read', 'ordinary', 'other', 'system']) {
          const r = await diff(
            '/open/system/storage-retention/preview',
            'POST',
            base,
            header('storage-' + name),
          );
          assert.equal(r.status, name === 'system' ? 200 : 401);
        }
      } finally {
        await shareStore.updateApps(old);
      }
    },
  );
  const query = async (sql, bind = []) =>
    (await sequelize.query(sql, { bind }))[0];
  const options = {
    ...base,
    dependenceCacheTypes: ['node', 'python3'],
    compactDatabase: true,
  };
  const confirmed = { ...options, confirmation: 'CLEAN' };
  const count = async () => ({
    instances: await query(
      'SELECT id,status FROM RunningInstances WHERE cron_id=8010 ORDER BY id',
    ),
    triggers: await query(
      'SELECT id FROM CronTriggers WHERE cron_id=8010 ORDER BY id',
    ),
    stats: await query(
      'SELECT date FROM CrontabStats WHERE ref_id=8010 ORDER BY date',
    ),
    pruned: await query(
      'SELECT trigger_id FROM CronPrunedUnknownRuns WHERE cron_id=8010 ORDER BY trigger_id',
    ),
    statFloor: await query('SELECT first_day FROM CronStatRetention'),
    manual: await query('SELECT trigger_id FROM CronManualSubmissions'),
  });
  const reset = async () => {
    for (const table of [
      'CronManualSubmissions',
      'CronPrunedUnknownRuns',
      'CronTriggers',
      'CronHistoryRetention',
      'CronStatRetention',
    ])
      await query('DELETE FROM ' + table);
    await RunningInstanceModel.destroy({ where: { cron_id: 8010 } });
    await CrontabStatModel.destroy({ where: { ref_id: 8010 } });
    await fs.rm(cache(), { recursive: true, force: true });
  };
  const seed = async () => {
    await reset();
    const now = Math.floor(Date.now() / 1000),
      old = now - 10 * 86400;
    for (const [i, state] of [
      'finished',
      'running',
      'queued',
      'pending',
      'recent',
      'open',
      'active',
      'unknown',
    ].entries()) {
      const id = 9100 + i;
      await RunningInstanceModel.create({
        id,
        cron_id: 8010,
        status: state === 'active' ? 0 : 1,
        started_at: old - 100,
        finished_at: old,
      });
      await query(
        "INSERT INTO CronTriggers(id,cron_id,source,state,owner,reason,started_at,observed_at,finished_at,instance_id,exit_pending) VALUES($1,8010,'manual',$2,'owner','restart',$3,$4,$5,$6,$7)",
        [
          'storage-' + state,
          ['running', 'queued', 'unknown'].includes(state) ? state : 'finished',
          (old - 100) * 1000,
          old * 1000,
          state === 'open' ? null : (state === 'recent' ? now : old) * 1000,
          id,
          Number(state === 'pending'),
        ],
      );
    }
    await query(
      "INSERT INTO CronManualSubmissions(trigger_id,token,snapshot) VALUES('storage-finished','fixture','{}')",
    );
    await CrontabStatModel.bulkCreate(
      ['2000-01-01', '2099-01-01'].map((date) => ({ ref_id: 8010, date })),
    );
    await fs.mkdir(cache('node', 'inner'), { recursive: true });
    await fs.writeFile(cache('node', 'inner', 'pkg'), 'ab青');
    await fs.symlink(log, cache('node', 'link'));
  };
  await t.test(
    'Storage cutoff protections, unknown runs, cascades, cache bytes and real VACUUM',
    async () => {
      await query(
        "INSERT INTO Crontabs(id,name,command,schedule,createdAt,updatedAt) VALUES(8010,'storage','true','0 * * * *',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
      );
      try {
        let original;
        for (const port of [node, native]) {
          await seed();
          const before = await count();
          const preview = ok(
            'POST ' + storage + '/preview',
            await diff(storage + '/preview', 'POST', options),
          ).data;
          assert.equal(preview.runningInstances, 2);
          assert.equal(preview.triggers, 2);
          assert.equal(preview.cronStats, 1);
          assert.equal(preview.dependenceCacheBytes, 5);
          assert.deepEqual(await count(), before);
          const disabled = JSON.parse(
            (
              await diff(storage + '/preview', 'POST', {
                runningInstanceRetentionDays: 0,
                cronStatRetentionDays: 0,
              })
            ).body,
          ).data;
          assert.equal(
            disabled.triggers + disabled.cronStats + disabled.runningInstances,
            0,
          );
          const result = await call(
            port,
            storage + '/cleanup',
            'POST',
            confirmed,
          );
          assert.equal(result.status, 200, result.body.slice(0, 150));
          const after = await count();
          assert.equal(after.instances.length, 6);
          assert.equal(after.triggers.length, 6);
          assert.deepEqual(after.stats, [{ date: '2099-01-01' }]);
          assert.deepEqual(after.manual, []);
          assert.deepEqual(after.pruned, [{ trigger_id: 'storage-unknown' }]);
          assert.equal(JSON.parse(result.body).data.compactedDatabase, true);
          await assert.rejects(fs.stat(cache('node')), { code: 'ENOENT' });
          assert.equal((await fs.stat(log)).size, 70000);
          const again = await call(
            port,
            storage + '/cleanup',
            'POST',
            confirmed,
          );
          assert.equal(JSON.parse(again.body).data.compactedDatabase, false);
          if (port === node) original = { result, after, again };
          else {
            assert.deepEqual({ result, after, again }, original);
            ok('POST ' + storage + '/cleanup', result);
          }
        }
      } finally {
        await reset();
        await query('DELETE FROM Crontabs WHERE id=8010');
      }
    },
  );
  await t.test(
    'Storage rolls back on SQL failure and preserves unprocessed exit evidence',
    async () => {
      await seed();
      const before = await count();
      try {
        await query(
          "CREATE TRIGGER storage_abort BEFORE DELETE ON CronTriggers BEGIN SELECT RAISE(ABORT,'rollback'); END",
        );
        try {
          assert.equal(
            (await call(native, storage + '/cleanup', 'POST', confirmed))
              .status,
            500,
          );
        } finally {
          await query('DROP TRIGGER storage_abort');
        }
        assert.deepEqual(await count(), before);
        const receipts = path.join(dir, 'db', 'cron-exits');
        await fs.mkdir(receipts, { recursive: true });
        const receipt = path.join(receipts, 'storage-finished');
        await fs.writeFile(receipt, 'pending');
        try {
          assert.equal(
            (await call(native, storage + '/cleanup', 'POST', confirmed))
              .status,
            503,
          );
          assert.equal(await fs.readFile(receipt, 'utf8'), 'pending');
          assert.deepEqual(await count(), before);
          assert.equal(
            await fs.readFile(cache('node', 'inner', 'pkg'), 'utf8'),
            'ab青',
          );
        } finally {
          await fs.unlink(receipt);
        }
        await fs.symlink(f(parent), cache('python3'));
        assert.equal(
          (await call(native, storage + '/cleanup', 'POST', confirmed)).status,
          500,
        );
        assert.deepEqual(await count(), before);
        assert.equal((await fs.stat(log)).size, 70000);
      } finally {
        await reset();
      }
    },
  );
  await RunningInstanceModel.destroy({ where: { cron_id: 8001 } });
};
