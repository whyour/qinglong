const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { execFileSync } = require('node:child_process');
const { setTimeout: sleep } = require('node:timers/promises');
const test = require('node:test');
const SockJS = require('sockjs-client');

async function eventually(check, label) {
  for (let i = 0; i < 400; i++) {
    const value = await check();
    if (value) return value;
    await sleep(50);
  }
  assert.fail('timed out waiting for ' + label);
}

function instruments(dir) {
  const install = (file, script) =>
    fs.writeFileSync(
      path.join(dir, 'bin', file),
      '#!/bin/bash\nset -eu\n' + script + '\n',
      { mode: 0o700 },
    );
  install('apt-get', 'exit 97');
  install(
    'pnpm',
    [
      'cd "$QL_DIR"',
      'echo "$*" >> calls',
      'case "$1" in',
      ' ls) if test -f hold; then touch checking; while test -f hold;do sleep .05;done;fi; cat inventory 2>/dev/null || true;;',
      ' add) echo "package-out"; echo "package-err" >&2',
      '   case "$3" in',
      '     slow-test) echo $$ > slow.pid; for i in {1..250};do if test -e release;then break;fi;sleep .05;done;;',
      '     broken-test) exit 2;;',
      '   esac',
      '   echo "$3 1.0" >> inventory;;',
      ' remove) if test "$4" = stubborn; then exit 1;fi; echo "removed $4";;',
      ' *) exit 3;;',
      'esac',
    ].join('\n'),
  );
  // Build a valid wheel without downloading packages or invoking build backends.
  execFileSync('python3', [
    '-c',
    [
      'import sys,zipfile,pathlib',
      'root=pathlib.Path(sys.argv[1])',
      'info="ql_fixture-1.0.dist-info/"',
      'items={"ql_fixture.py":"value = 3145",info+"METADATA":"Metadata-Version: 2.1\\nName: ql-fixture\\nVersion: 1.0\\n",info+"WHEEL":"Wheel-Version: 1.0\\nRoot-Is-Purelib: true\\nTag: py3-none-any\\n"}',
      'items[info+"RECORD"]="".join(p+",,\\n" for p in [*items,info+"RECORD"])',
      'with zipfile.ZipFile(root/"ql_fixture-1.0-py3-none-any.whl","w") as z:',
      ' for p,s in items.items(): z.writestr(p,s)',
    ].join('\n'),
    dir,
  ]);
  const python = '/usr/local/bin/python3';
  const site = execFileSync(
    python,
    [
      '-c',
      'import sys;print("lib/python%d.%d/site-packages"%sys.version_info[:2])',
    ],
    { encoding: 'utf8' },
  ).trim();
  const prefix = process.env.PYTHON_HOME || path.join(dir, 'offline');
  const siteDir = path.join(prefix, site);
  const env =
    'export PYTHONPATH="' +
    siteDir +
    '"\nexport PIP_NO_INDEX=1 PIP_FIND_LINKS="$QL_DIR"\n';
  install('python3', env + 'exec ' + python + ' "$@"');
  install(
    'pip3',
    env +
      'if [[ "$1" == install ]];then export PIP_PREFIX="' +
      prefix +
      '";fi\nexec ' +
      python +
      ' -m pip "$@"',
  );
  return path.join(siteDir, 'ql_fixture.py');
}

module.exports = async function dependencies(
  t,
  { dir, db, node, rust, call, token },
  mark,
) {
  const file = instruments(dir);
  const base = '/api/dependencies';
  const row = (id) =>
    db.prepare('SELECT * FROM Dependences WHERE id=?').get(id);
  const status = (id, s) =>
    eventually(
      () => row(id)?.status === s,
      'dependency ' + id + ' reaching ' + s,
    );
  const count = (text) =>
    fs
      .readFileSync(path.join(dir, 'calls'), 'utf8')
      .split('\n')
      .filter((s) => s === text).length;
  const both = [node, rust];
  const send = async (addr, method, suffix, body) => {
    const r = await call(addr, base + suffix, method, body, token);
    assert.equal(r.status, 200, method + suffix + ' ' + JSON.stringify(r.body));
    assert.equal(r.body.code, 200);
    return r.body;
  };
  const normalize = (doc) => {
    assert.ok(doc.id > 0);
    for (const key of ['createdAt', 'updatedAt', 'timestamp'])
      assert.ok(Number.isFinite(Date.parse(doc[key])), key);
    const { id, timestamp, createdAt, updatedAt, log, ...rest } = doc;
    assert.ok(Array.isArray(log));
    return { ...rest, hasLog: !!log.length };
  };
  const events = [];
  const ws = new SockJS(rust + '/api/ws?token=' + token, null, {
    transports: ['websocket'],
  });
  t.after(() => ws.close());
  ws.onmessage = ({ data }) => events.push(JSON.parse(data));
  await eventually(() => ws.readyState === SockJS.OPEN, 'dependency socket');
  await t.test(
    'create, edit, reinstall, ordered cancellation and real uninstall attempts',
    async () => {
      const results = [];
      for (const addr of both) {
        const history = [];
        fs.writeFileSync(path.join(dir, 'inventory'), '');
        fs.writeFileSync(path.join(dir, 'calls'), '');
        const create = await send(addr, 'POST', '', [
          { type: 0, name: '  initial-test ', remark: 'memo' },
          { type: 0, name: 'broken-test' },
        ]);
        history.push(create.data.map(normalize));
        const [first, failed] = create.data;
        const id = first.id;
        assert.equal(first.status, 6);
        await status(id, 1);
        await status(failed.id, 2);
        await eventually(
          () =>
            ['package-out', 'package-err'].every((s) =>
              row(id).log.includes(s),
            ),
          'both output streams',
        );
        // develop queues its final log independently from the installed
        // status. Wait for each operation's own receipt before the next write.
        const settled = (count) =>
          eventually(
            () =>
              JSON.parse(row(id).log).filter((line) =>
                /结束时间|end time/i.test(line),
              ).length === count,
            'install completion log ' + count,
          );
        await settled(1);
        const edit = await send(addr, 'PUT', '', {
          id,
          name: 'revised',
          type: 0,
        });
        history.push(normalize(edit.data));
        assert.equal(edit.data.remark, 'memo');
        await status(id, 1);
        await settled(2);
        const again = await send(addr, 'PUT', '/reinstall', [id, id]);
        history.push(again.data.map(normalize));
        assert.deepEqual(again.data[0].log, []);
        await status(id, 1);
        await settled(1);
        assert.equal(count('add -g revised'), 2);
        const slow = await send(addr, 'POST', '', [
          { name: 'slow-test', type: 0 },
          { name: 'never-test', type: 0 },
        ]);
        const [running, waiting] = slow.data;
        const pidFile = path.join(dir, 'slow.pid');
        await eventually(
          () => fs.existsSync(pidFile),
          'blocked package process',
        );
        const pid = Number(fs.readFileSync(pidFile, 'utf8'));
        assert.ok(Number.isSafeInteger(pid) && pid > 1);
        assert.doesNotThrow(() => process.kill(pid, 0));
        assert.equal(row(waiting.id).status, 6);
        history.push(await send(addr, 'PUT', '/cancel', [waiting.id]));
        assert.equal(row(waiting.id).status, 7);
        if (addr === rust)
          assert.equal(
            (await call(addr, base + '/reinstall', 'PUT', [running.id], token))
              .status,
            409,
          );
        const stop = await send(addr, 'PUT', '/cancel', [running.id]);
        assert.deepEqual(stop, { code: 200 });
        await status(running.id, 7);
        if (addr === rust) {
          assert.throws(() => process.kill(pid, 0), { code: 'ESRCH' });
          assert.equal(
            db.prepare('SELECT count(*) n FROM RustDependencyQueue').get().n,
            0,
          );
        } else {
          fs.writeFileSync(path.join(dir, 'release'), '');
          await eventually(
            () => !fs.existsSync('/proc/' + pid),
            'develop process stopped',
          );
          fs.unlinkSync(path.join(dir, 'release'));
        }
        fs.unlinkSync(pidFile);
        assert.equal(count('add -g never-test'), 0);
        const del = await send(addr, 'DELETE', '', [id]);
        history.push(del.data.map(normalize));
        await eventually(() => !row(id), 'ordinary uninstall');
        assert.equal(count('remove -g -- revised'), 1);
        const stubborn = (
          await send(addr, 'POST', '', [{ name: 'stubborn', type: 0 }])
        ).data[0].id;
        await status(stubborn, 1);
        const force = await send(addr, 'DELETE', '/force', [stubborn]);
        history.push(force.data.map(normalize));
        await eventually(() => !row(stubborn), 'force uninstall');
        assert.equal(count('remove -g -- stubborn'), 1);
        if (addr === rust) {
          for (const [type, state] of [
            ['installDependence', 0],
            ['installDependence', 1],
            ['uninstallDependence', 4],
          ]) {
            await eventually(
              () =>
                events.some(
                  (e) =>
                    e.type === type &&
                    e.status === state &&
                    e.references.includes(id),
                ),
              type + ' ' + state,
            );
          }
        }
        results.push(history);
      }
      assert.deepEqual(results[1], results[0]);
      for (const k of [
        'POST /api/dependencies',
        'PUT /api/dependencies',
        'PUT /api/dependencies/reinstall',
        'PUT /api/dependencies/cancel',
        'DELETE /api/dependencies',
        'DELETE /api/dependencies/force',
      ])
        mark(k, 'matched');
    },
  );
  await t.test(
    'refresh active, same job, contention, stale snapshot, missing packages and history',
    async () => {
      const hold = path.join(dir, 'hold'),
        checking = path.join(dir, 'checking');
      for (const addr of both) {
        const seed = (id, name) =>
          db
            .prepare(
              "INSERT OR REPLACE INTO Dependences(id,name,type,log,status,createdAt,updatedAt) VALUES(?,?,0,'[]',1,'2026-01-01 00:00:00.000 +00:00','2026-01-01 00:00:00.000 +00:00')",
            )
            .run(id, name);
        seed(77, 'not-installed');
        seed(78, 'changed');
        seed(79, 'present@1.0');
        fs.writeFileSync(path.join(dir, 'inventory'), 'present 1.0\n');
        fs.rmSync(checking, { force: true });
        fs.writeFileSync(hold, '');
        const fetchJob = async (s) => {
          const r = await fetch(addr + base + '/refresh/' + s, {
            headers: { authorization: 'Bearer ' + token },
            signal: AbortSignal.timeout(5000),
          });
          assert.equal(r.headers.get('cache-control'), 'no-store');
          return (await r.json()).data;
        };
        const body = { type: 'nodejs' };
        let job;
        try {
          job = (await send(addr, 'POST', '/refresh', body)).data;
          assert.match(
            job.id,
            /^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/,
          );
          assert.deepEqual(job, {
            id: job.id,
            type: 'nodejs',
            state: 'running',
          });
          await eventually(
            () => fs.existsSync(checking),
            'probe has captured the snapshot',
          );
          assert.deepEqual(await fetchJob('active'), job);
          assert.deepEqual(
            (await send(addr, 'POST', '/refresh', body)).data,
            job,
          );
          const conflict = await call(
            addr,
            base + '/refresh',
            'POST',
            { type: 'python3' },
            token,
          );
          assert.equal(conflict.status, 409);
          assert.deepEqual(conflict.body, {
            code: 409,
            message: 'Another dependency refresh is already running',
          });
          db.exec(
            "UPDATE Dependences SET updatedAt='2026-01-02 00:00:00.000 +00:00' WHERE id=78",
          );
        } finally {
          fs.rmSync(hold, { force: true });
        }
        await eventually(
          async () => (await fetchJob(job.id)).state === 'completed',
          'refresh completion',
        );
        assert.deepEqual(await fetchJob(job.id), {
          ...job,
          state: 'completed',
        });
        assert.equal(await fetchJob('active'), null);
        assert.deepEqual(
          [77, 78, 79].map((id) => row(id).status),
          [2, 1, 1],
        );
        db.exec('DELETE FROM Dependences WHERE id IN (77,78,79)');
      }
      for (const k of [
        'POST /api/dependencies/refresh',
        'GET /api/dependencies/refresh/active',
        'GET /api/dependencies/refresh/:id',
      ])
        mark(k, 'matched');
    },
  );
  await t.test(
    'install and uninstall a real offline wheel and refresh Python metadata',
    async () => {
      for (const addr of both) {
        const id = (
          await send(addr, 'POST', '', [{ name: 'ql-fixture==1.0', type: 1 }])
        ).data[0].id;
        await eventually(() => [1, 2].includes(row(id).status), 'pip install');
        assert.equal(row(id).status, 1, row(id).log.slice(-650));
        assert.equal(fs.readFileSync(file, 'utf8'), 'value = 3145');
        const job = (await send(addr, 'POST', '/refresh', { type: 'python3' }))
          .data;
        await eventually(
          async () =>
            (await send(addr, 'GET', '/refresh/' + job.id)).data.state ===
            'completed',
          'Python metadata',
        );
        assert.equal(row(id).status, 1);
        await send(addr, 'DELETE', '', [id]);
        await eventually(
          () => [undefined, 5].includes(row(id)?.status),
          'pip uninstall',
        );
        assert.equal(row(id), undefined, row(id)?.log.slice(-400));
        assert.equal(fs.existsSync(file), false);
      }
    },
  );
  await t.test(
    'invalid input, rollback of a batch, duplicate lease, uninstall failure and Linux probe',
    async () => {
      for (const addr of both) {
        for (const [suffix, payload] of [
          ['/refresh', { type: 'linux' }],
          ['', [{ name: 'missing-type' }]],
        ]) {
          assert.equal(
            (await call(addr, base + suffix, 'POST', payload, token)).status,
            400,
          );
        }
      }
      for (const bad of [
        { type: 0, name: '--help' },
        { type: 1, name: '../requirements.txt' },
        { type: 2, name: 'bad name' },
      ]) {
        assert.equal(
          (
            await call(
              rust,
              base,
              'POST',
              [{ type: 0, name: 'rollback-test' }, bad],
              token,
            )
          ).status,
          400,
        );
        assert.equal(
          db
            .prepare(
              "SELECT count(*) n FROM Dependences WHERE name='rollback-test'",
            )
            .get().n,
          0,
        );
      }
      fs.writeFileSync(path.join(dir, 'inventory'), '');
      const id = (await send(rust, 'POST', '', [{ name: 'stubborn', type: 0 }]))
        .data[0].id;
      await status(id, 1);
      await send(rust, 'DELETE', '', [id]);
      await status(id, 5);
      const present = (
        await send(rust, 'POST', '', [{ name: 'bash', type: 2 }])
      ).data[0].id;
      await status(present, 1);
      assert.match(row(present).log, /Skipping install|跳过安装/);
    },
  );
};
if (require.main === module)
  test('dependency differential', { timeout: 140000 }, async (t) => {
    const context = await require('./standalone-fixture.cjs')(t);
    const done = new Set();
    await module.exports(t, context, (k) => done.add(k));
    assert.equal(done.size, 9);
  });
