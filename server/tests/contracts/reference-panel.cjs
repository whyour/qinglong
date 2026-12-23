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
  const { HttpServerService } = fromBase('./back/services/http');
  const server = await fromBase('typedi')
    .Container.get(HttpServerService)
    .initialize(app, 0);
  let grpc;
  await fromBase('./back/loaders/sock').default({ server });
  process.on('message', async (message) => {
    if (message.scheduler) {
      if (message.scheduler === 'stop') {
        grpc?.getServer().forceShutdown();
        grpc = undefined;
      } else {
        const { GrpcServerService } = fromBase('./back/services/grpc');
        grpc = new GrpcServerService();
        await grpc.initialize();
        const { readiness } = fromBase('./back/schedule/client').default;
        // As in the upgrade probe, this isolated scheduler has no plans to restore.
        readiness.configure(async () => {});
        for (let attempt = 0; !(await readiness.recover()); attempt++) {
          if (attempt === 9) {
            process.send({ scheduler: message.scheduler, failed: true });
            return;
          }
          await new Promise((resolve) => setTimeout(resolve, 300));
        }
      }
      process.send({ scheduler: message.scheduler });
    }
    if (message.lang === 'zh' || message.lang === 'en') {
      fromBase('./back/shared/i18n').setLang(message.lang, false);
      process.send({ lang: message.lang });
    }
  });
  process.on('disconnect', async () => {
    grpc?.getServer().forceShutdown();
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
      async scheduler(mode) {
        const ack = receive((m) => m.scheduler === mode);
        child.send({ scheduler: mode });
        if ((await ack).failed)
          throw Error('Reference scheduler did not recover');
      },
      async language(lang) {
        const ack = receive((m) => m.lang === lang);
        child.send({ lang });
        if ((await ack).failed)
          throw Error('Reference scheduler did not recover');
      },
      async stop() {
        if (child.connected) child.disconnect();
        await exited;
      },
    };
  };
}
