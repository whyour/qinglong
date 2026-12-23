const methods = [
  'getEnvs',
  'createEnv',
  'updateEnv',
  'deleteEnvs',
  'moveEnv',
  'disableEnvs',
  'enableEnvs',
  'updateEnvNames',
  'getEnvById',
  'systemNotify',
  'recordNotifyLog',
  'getCronDetail',
  'createCron',
  'updateCron',
  'deleteCrons',
  'getCrons',
  'getCronById',
  'enableCrons',
  'disableCrons',
  'runCrons',
];
let closed = false;
const api = Object.fromEntries(
  methods.map((method) => [
    method,
    async (params = {}) => {
      if (closed) throw new Error('Channel has been shut down');
      return require('./script-api.cjs')(method, params);
    },
  ]),
);
api.close = () => {
  closed = true;
};
process.on('SIGTERM', () => {
  api.close();
  process.exit(0);
});

process.on('SIGINT', () => {
  api.close();
  process.exit(0);
});

process.on('unhandledRejection', (reason, promise) => {
  if (reason instanceof Error) {
    if (reason.stack) {
      const relevantStack = reason.stack
        .split('\n')
        .filter((line) => {
          return (
            !line.includes('node:internal') &&
            !line.includes('processTicksAndRejections')
          );
        })
        .join('\n');
      console.error(relevantStack);
    }
  } else {
    console.error(reason);
  }
});

module.exports = api;
