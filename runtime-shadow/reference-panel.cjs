const { fork } = require('node:child_process');
const { once } = require('node:events');
const { createRequire } = require('node:module');
const path = require('node:path');

async function serve() {
  const fromBase = createRequire(path.join(process.cwd(), 'package.json'));
  fromBase('reflect-metadata');
  fromBase('typedi').Container.set('logger', console);
  const app = fromBase('express')();
  fromBase('./back/loaders/express').default({ app });
  const server = app.listen(0, '127.0.0.1');
  await once(server, 'listening');
  await fromBase('./back/loaders/sock').default({ server });
  process.on('message', (message) => {
    if (message.lang === 'zh' || message.lang === 'en') {
      fromBase('./back/shared/i18n').setLang(message.lang, false);
      process.send({ lang: message.lang });
    }
  });
  process.on('disconnect', async () => {
    await new Promise((resolve) => server.close(resolve));
    await fromBase('./back/shared/store').keyvStore.disconnect();
    await fromBase('./back/data').sequelize.close();
  });
  process.send({ port: server.address().port });
}

if (require.main === module) {
  serve().catch((error) => {
    console.error(error.message);
    process.exit(1);
  });
} else {
  module.exports = async function startReference(root) {
    const fromBase = createRequire(path.join(root, 'package.json'));
    const env = {
      ...process.env,
      TS_NODE_PROJECT: path.join(root, 'back/tsconfig.json'),
    };
    delete env.QL_EXPERIMENTAL_RUST_HTTP_SOCKET;
    const child = fork(__filename, [], {
      cwd: root,
      env,
      execArgv: ['-r', fromBase.resolve('ts-node/register/transpile-only')],
      stdio: ['ignore', 'ignore', 'inherit', 'ipc'],
    });
    const exited = once(child, 'exit');
    const receive = (matches) =>
      new Promise((resolve, reject) => {
        const cleanup = () => {
          child.off('message', onMessage);
          child.off('exit', onExit);
          child.off('error', onError);
        };
        const onMessage = (msg) => {
          if (matches(msg)) {
            cleanup();
            resolve(msg);
          }
        };
        const onError = (err) => {
          cleanup();
          reject(err);
        };
        const onExit = () =>
          onError(new Error('Baseline panel exited before response'));
        child.on('message', onMessage);
        child.once('exit', onExit);
        child.once('error', onError);
      });
    const { port } = await receive((m) => m.port);
    return {
      port,
      async language(lang) {
        const ack = receive((m) => m.lang === lang);
        child.send({ lang });
        await ack;
      },
      async stop() {
        if (child.connected) child.disconnect();
        await exited;
      },
    };
  };
}
