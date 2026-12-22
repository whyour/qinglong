const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const { once } = require('node:events');
const { setTimeout: sleep } = require('node:timers/promises');
const test = require('node:test');
const SockJS = require('sockjs-client');

async function waitFor(check, what) {
  for (let i = 0; i < 250; i++) {
    if (check()) return;
    await sleep(50);
  }
  assert.fail('Timed out waiting for ' + what);
}

module.exports = async function subscriptions(
  t,
  { dir, db, node, rust, call, token },
  mark,
) {
  const root = '/api/subscriptions';
  const server = http.createServer((req, res) => {
    if (req.url !== '/owner/payload.sh') return res.writeHead(404).end();
    res.end('echo fixture-subscribed\n');
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  t.after(() => server.close());
  const url = 'http://127.0.0.1:' + server.address().port + '/owner/payload.sh';
  const payload = {
    alias: 'series/nightly',
    type: 'file',
    url,
    schedule_type: 'crontab',
    schedule: '0 0 1 1 *',
    autoAddCron: false,
    autoDelCron: false,
    sub_before: 'echo fixture-before',
    sub_after: 'echo fixture-after',
  };
  const row = (id) =>
    db.prepare('SELECT * FROM Subscriptions WHERE id=?').get(id);
  const read = (p) => fs.readFileSync(path.join(dir, p), 'utf8');
  const starts = (id) =>
    fs.existsSync(path.join(dir, 'started'))
      ? read('started')
          .trim()
          .split('\n')
          .filter((v) => Number(v) === id).length
      : 0;
  const api = async (addr, method, tail, body) => {
    const res = await call(addr, root + tail, method, body, token);
    assert.equal(
      res.status,
      200,
      method + ' ' + tail + ' ' + JSON.stringify(res.body),
    );
    assert.equal(res.body.code, 200);
    return res.body;
  };
  const normal = (obj, id) => {
    const v = structuredClone(obj);
    if (v.data) {
      assert.equal(v.data.id, id);
      for (const key of ['createdAt', 'updatedAt']) {
        assert.ok(Number.isFinite(Date.parse(v.data[key])));
        delete v.data[key];
      }
      if (v.data.command !== undefined) {
        const prefix = "SUB_ID='" + id + "' ql ";
        assert.ok(v.data.command.startsWith(prefix));
        v.data.command = v.data.command.slice(prefix.length);
      }
      delete v.data.id;
    }
    return v;
  };
  const events = [];
  const ws = new SockJS(rust + '/api/ws?token=' + token, null, {
    transports: ['websocket'],
  });
  t.after(() => ws.close());
  ws.onmessage = ({ data }) => events.push(JSON.parse(data));
  await waitFor(() => ws.readyState === SockJS.OPEN, 'SockJS');
  await t.test(
    'seven subscription writes against develop, including actual loopback file download, hooks and stop',
    async () => {
      const evidence = [];
      for (const address of [node, rust]) {
        const results = {};
        const create = await api(address, 'POST', '', payload);
        const id = create.data.id;
        assert.ok(id > 0 && row(id).name === payload.alias);
        assert.ok(create.data.command.includes("ql 'raw'"));
        results['POST ' + root] = normal(create, id);
        const write = async (method, tail, body = [id]) => {
          const out = await api(address, method, tail, body);
          results[method + ' ' + root + tail] = normal(out, id);
        };
        await write('PUT', '/disable');
        assert.equal(row(id).is_disabled, 1);
        await write('PUT', '', { ...payload, id, name: 'demo' });
        assert.equal(row(id).name, 'demo');
        assert.equal(row(id).is_disabled, 1);
        await write('PUT', '/enable');
        assert.equal(row(id).is_disabled, 0);
        await write('PUT', '/run');
        await waitFor(
          () => starts(id) === 1 && row(id).status === 1,
          'raw file settlement',
        );
        assert.equal(row(id).pid, null);
        const log = read('log/' + row(id).log_path);
        for (const needle of [
          'fixture-before',
          'fixture-stderr',
          'fixture-after',
          'ARG=<raw>',
          'ARG=<false>',
          '　　　　　',
        ])
          assert.ok(log.includes(needle), needle + ' ' + log.slice(-420));
        assert.ok(log.indexOf('fixture-before') < log.indexOf('ARG=<raw>'));
        assert.ok(log.indexOf('fixture-after') > log.indexOf('ARG=<raw>'));
        for (const p of [
          'scripts/raw_owner_payload.sh',
          'raw/owner_payload.sh',
        ]) {
          assert.equal(read(p), 'echo fixture-subscribed\n');
          fs.unlinkSync(path.join(dir, p));
        }
        if (address === rust) {
          await waitFor(
            () =>
              events.some(
                (v) =>
                  v.type === 'runSubscriptionEnd' && v.references.includes(id),
              ),
            'completion notification',
          );
        }
        await api(address, 'PUT', '', {
          ...payload,
          id,
          url: 'https://example.invalid/slow.sh',
          sub_before: '',
          sub_after: '',
        });
        await api(address, 'PUT', '/run', [id]);
        await waitFor(
          () => starts(id) === 2 && row(id).pid > 1 && row(id).status === 0,
          'owned long task',
        );
        const pid = row(id).pid;
        if (address === rust) {
          await api(address, 'PUT', '/run', [id, id]);
          assert.equal(
            (await call(address, root, 'DELETE', [id], token)).status,
            409,
          );
          assert.equal(starts(id), 2);
        }
        await write('PUT', '/stop');
        await waitFor(
          () => row(id).pid === null && row(id).status === 1 && !alive(pid),
          'child reaped',
        );
        await write('DELETE', '');
        assert.equal(row(id), undefined);
        evidence.push(results);
      }
      assert.deepEqual(evidence[1], evidence[0]);
      assert.equal(Object.keys(evidence[1]).length, 7);
      for (const k of Object.keys(evidence[1])) mark(k, 'matched');
    },
  );
  await t.test(
    'rearm interval as cron, cancel and remove, preserve the repo argv',
    async () => {
      const sub = {
        alias: 'timers',
        type: 'public-repo',
        url: 'https://example.invalid/owner/repo.git',
        schedule_type: 'interval',
        interval_schedule: { type: 'seconds', value: 2 },
        whitelist: "abc' def",
        branch: 'stable',
        autoAddCron: true,
        autoDelCron: false,
      };
      const {
        data: { id },
      } = await api(rust, 'POST', '', sub);
      await waitFor(() => starts(id) >= 1 && row(id).status === 1, 'interval');
      const log = read('log/' + row(id).log_path);
      for (const arg of [
        'repo',
        sub.url,
        sub.whitelist,
        'stable',
        'true',
        'false',
      ])
        assert.ok(log.includes('ARG=<' + arg + '>'));
      await api(rust, 'PUT', '/disable', [id]);
      const count = starts(id);
      await sleep(2400);
      assert.equal(starts(id), count);
      await api(rust, 'PUT', '', {
        ...sub,
        id,
        schedule_type: 'crontab',
        interval_schedule: null,
        schedule: '*/2 * * * * *',
      });
      await api(rust, 'PUT', '/enable', [id]);
      await waitFor(() => starts(id) > count && row(id).status === 1, 'cron');
      await api(rust, 'DELETE', '', [id]);
      assert.ok(
        !db.prepare('SELECT id FROM RustSubscriptionClock WHERE id=?').get(id),
      );
      assert.ok(
        !db.prepare('SELECT id FROM RustSubscriptionQueue WHERE id=?').get(id),
      );
    },
  );
  await t.test(
    'private credentials, shared storage and atomic validation',
    async () => {
      const repo = {
        ...payload,
        type: 'private-repo',
        url: 'https://example.invalid/team/project.git',
        pull_type: 'user-pwd',
        pull_option: { username: 'user', password: 'fixture@secret' },
        alias: 'private/one',
        branch: 'release',
      };
      const create = async (doc) => {
        const res = await call(rust, root, 'POST', doc, token);
        assert.equal(res.status, 200);
        assert.ok(!res.body.data.command.includes('fixture@secret'));
        return res.body.data.id;
      };
      const first = await create(repo);
      const second = await create({
        ...repo,
        alias: 'private/two',
        branch: 'release/one',
      });
      const raw = await create({ ...payload, alias: 'files/other' });
      const base = path.join(dir, 'repo/team_project_release');
      const nested = path.join(base, 'one');
      const script = path.join(dir, 'scripts/raw_owner_payload.sh');
      fs.mkdirSync(nested, { recursive: true });
      fs.writeFileSync(script, 'test');
      await api(rust, 'DELETE', '?force=true', [first]);
      assert.ok(fs.existsSync(nested));
      fs.unlinkSync(script);
      fs.symlinkSync(nested, script);
      assert.equal(
        (await call(rust, root + '?force=true', 'DELETE', [second, raw], token))
          .status,
        400,
      );
      assert.ok(row(second) && row(raw) && fs.existsSync(nested));
      fs.unlinkSync(script);
      fs.writeFileSync(script, 'test');
      await api(rust, 'DELETE', '?force=true', [second, raw]);
      assert.ok(!fs.existsSync(nested) && !fs.existsSync(script));
    },
  );
  await t.test(
    'invalid input, subscription lock and process identity',
    async () => {
      const post = (body) => call(rust, root, 'POST', body, token);
      for (const alias of ['../bad', '/abs', 'a//b', '~ssh', 'a/./b', 'a b'])
        assert.equal((await post({ ...payload, alias })).status, 400);
      assert.equal(
        (await post({ ...payload, schedule: 'invalid' })).body.code,
        400,
      );
      assert.equal(
        (await post({ ...payload, type: 'private-repo' })).status,
        400,
      );
      assert.equal(
        (
          await post({
            ...payload,
            schedule_type: 'interval',
            interval_schedule: { type: 'seconds', value: 0 },
          })
        ).status,
        400,
      );
      const lock = path.join(dir, 'scripts.subscriptions.lock');
      fs.mkdirSync(lock);
      const pending = post({ ...payload, alias: 'protected' });
      await sleep(200);
      assert.equal(
        db
          .prepare(
            "SELECT COUNT(*) c FROM Subscriptions WHERE alias='protected'",
          )
          .get().c,
        0,
      );
      fs.rmdirSync(lock);
      const {
        body: {
          data: { id },
        },
      } = await pending;
      assert.equal(
        (await post({ ...payload, alias: 'protected' })).status,
        409,
      );
      db.prepare('UPDATE Subscriptions SET pid=? WHERE id=?').run(
        process.pid,
        id,
      );
      assert.equal(
        (await call(rust, root + '/stop', 'PUT', [id], token)).status,
        409,
      );
      db.prepare('UPDATE Subscriptions SET pid=NULL WHERE id=?').run(id);
      await api(rust, 'DELETE', '?force=true', [id]);
      assert.ok(!row(id));
    },
  );
};
function alive(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch (e) {
    if (e.code === 'ESRCH') return false;
    throw e;
  }
}
if (require.main === module)
  test('subscription differential', { timeout: 120000 }, async (t) => {
    const context = await require('./standalone-fixture.cjs')(t);
    const passed = new Set();
    await module.exports(t, context, (k) => passed.add(k));
    assert.equal(passed.size, 7);
  });
