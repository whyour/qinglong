// Only called at Rust listeners. The gate consumes the file only after the
// suite's assertions (including persistent effects) have all passed.
const fs = require('node:fs');
module.exports = function observe(response, method, body) {
  const file = process.env.QL_CRON_OBSERVATIONS;
  if (
    !file ||
    method === 'HEAD' ||
    response.status !== 200 ||
    body?.code !== 200 ||
    body.data === false
  )
    return;
  const pathname = new URL(response.url).pathname;
  if (!/^\/(api|open)\/crons(?:\/|$)/.test(pathname)) return;
  const path = pathname
    .replace(/^\/open\//, '/api/')
    .replace(/\/$/, '')
    .replace(/\/crons\/\d+(?=\/|$)/, '/crons/:id')
    .replace(/\/instances\/\d+\/stop$/, '/instances/:instanceId/stop');
  fs.appendFileSync(file, method + ' ' + path + '\n');
};
