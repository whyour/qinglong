const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const fs = require('node:fs/promises');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const readline = require('node:readline');
const test = require('node:test');

function request(socketPath, pathname, method = 'GET') {
  return new Promise((resolve, reject) => {
    const req = http.request({ socketPath, path: pathname, method }, (res) => {
      const chunks = [];
      res.on('data', (part) => chunks.push(part));
      res.on('error', reject);
      res.on('end', () =>
        resolve({
          status: res.statusCode,
          body: Buffer.concat(chunks).toString(),
        }),
      );
    });
    req.on('error', reject);
    req.end();
  });
}

test(
  'the Rust read service matches the Node cron router on the same SQLite database',
  { timeout: 30000 },
  async (t) => {
    // Configure before requiring any panel modules. No production data or scheduler.
    const directory = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-contract-'));
    process.env.QL_DIR = directory;
    process.env.QL_DATA_DIR = directory;
    await fs.writeFile(path.join(directory, '.env'), '');
    await fs.mkdir(path.join(directory, 'db'));
    require('reflect-metadata');
    const express = require('express');
    const { Container } = require('typedi');
    const { sequelize } = require('../../../back/data');
    const { CrontabModel } = require('../../../back/data/cron');
    const { CrontabViewModel } = require('../../../back/data/cronView');
    Container.set('logger', console);
    const app = express();
    const router = express.Router();
    require('../../../back/api/cron').default(router);
    app.use('/api', router);
    const nodeSocket = path.join(directory, 'node.sock');
    const server = app.listen(nodeSocket);
    await once(server, 'listening');
    let shadow;
    let exited;
    t.after(async () => {
      if (shadow && shadow.exitCode === null && !shadow.signalCode)
        shadow.kill('SIGTERM');
      if (exited) await exited;
      await new Promise((resolve) => server.close(resolve));
      await sequelize.close();
      await fs.rm(directory, { recursive: true, force: true });
    });
    await CrontabModel.sync();
    await CrontabViewModel.sync();
    const binary =
      process.env.QL_SHADOW_BIN ||
      path.join(__dirname, '../../target/release/qinglong-server');
    shadow = spawn(binary, [path.join(directory, 'db/database.sqlite')], {
      stdio: ['ignore', 'pipe', 'inherit'],
    });
    exited = once(shadow, 'exit');
    const lines = readline.createInterface({ input: shadow.stdout });
    const socket = await Promise.race([
      once(lines, 'line').then(([line]) => line),
      exited.then(() => {
        throw new Error('shadow exited before accepting connections');
      }),
    ]);
    assert.equal((await fs.stat(path.dirname(socket))).mode & 0o777, 0o700);
    async function compare(pathname) {
      const [node, rust] = await Promise.all([
        request(nodeSocket, pathname),
        request(socket, pathname),
      ]);
      assert.equal(node.status, 200);
      assert.equal(rust.status, node.status);
      assert.deepEqual(JSON.parse(rust.body), JSON.parse(node.body));
      return JSON.parse(node.body);
    }
    const views = '/api/crons/views';
    const name = '中文 & 50%/task.log';
    const detail = '/api/crons/detail?log_path=' + encodeURIComponent(name);
    assert.deepEqual((await compare(views)).data, []);
    assert.deepEqual(await compare(detail), { code: 200 });
    await CrontabViewModel.bulkCreate([
      {
        name: '收藏',
        position: 10,
        sorts: [{ property: 'name', type: 'ASC' }],
        filters: [],
        isDisabled: 1,
      },
      {
        name: '系统',
        position: 21.5,
        filterRelation: null,
        filters: [{ property: 'status', value: '0' }],
      },
    ]);
    assert.deepEqual(
      (await compare(views)).data.map((x) => x.name),
      ['系统', '收藏'],
    );
    const row = await CrontabModel.create({
      name: '任务',
      command: 'echo test',
      schedule: '@boot',
      log_path: name,
      saved: false,
      labels: ['one', '二'],
      extra_schedules: [{ schedule: '0 0 * * *' }],
      skip_if_pending: true,
    });
    assert.equal((await compare(detail)).data.saved, false);
    await row.update({ saved: true, skip_if_pending: false, labels: [] });
    assert.equal((await compare(detail)).data.skip_if_pending, false);
    assert.equal((await request(socket, views, 'POST')).status, 405);
    assert.equal((await request(socket, '/api/crons/run', 'PUT')).status, 404);
    await sequelize.query(
      "UPDATE Crontabs SET createdAt='2022-04-03 12:01:07',updatedAt='invalid' WHERE id=$id",
      { bind: { id: row.id } },
    );
    const imported = (await compare(detail)).data;
    assert.equal(imported.createdAt, '2022-04-03T12:01:07.000Z');
    assert.equal(imported.updatedAt, null);
    await row.destroy();
    assert.deepEqual(await compare(detail), { code: 200 });
  },
);
