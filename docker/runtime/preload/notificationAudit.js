// Delivery succeeded or failed independently of the local audit service.
module.exports = async function reportNotificationAudit(payload) {
  try {
    if (!process.env.QL_DIR) return;
    const request = require('./script-api.cjs');
    for (const record of Array.isArray(payload) ? payload : [payload])
      await request('recordNotifyLog', record);
  } catch (_) {
    // A stopped panel must not change a script's notification result.
  }
};
