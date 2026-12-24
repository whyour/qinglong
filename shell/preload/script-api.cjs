// The standalone panel exposes only the legacy task operations on this socket.
// Never fall back to TCP, forward user headers, or pass a panel session to a task.
const http = require('node:http');
const path = require('node:path');

function request(method, route, payload, timeout = 30000) {
  const body = payload === undefined ? undefined : JSON.stringify(payload);
  return new Promise((resolve, reject) => {
    const req = http.request(
      {
        socketPath: path.join(
          process.env.QL_RUST_BASE || process.env.QL_DIR,
          '.qlapi/api.sock',
        ),
        method,
        path: route,
        agent: false,
        headers:
          body === undefined
            ? {}
            : {
                'Content-Type': 'application/json',
                'Content-Length': Buffer.byteLength(body),
              },
      },
      (res) => {
        const chunks = [];
        res.on('error', reject);
        res.on('data', (chunk) => chunks.push(chunk));
        res.on('end', () => {
          try {
            const result = JSON.parse(Buffer.concat(chunks).toString());
            if (typeof result.code !== 'number') {
              reject(new Error(result.message || 'Invalid task API response'));
            } else resolve(result);
          } catch {
            reject(new Error('Task API unavailable (' + res.statusCode + ')'));
          }
        });
      },
    );
    const timer = setTimeout(
      () => req.destroy(new Error('Task API timeout')),
      timeout,
    );
    req.on('close', () => clearTimeout(timer));
    req.on('error', reject);
    req.end(body);
  });
}

const envKeys = ['id', 'name', 'value', 'remarks', 'status', 'position'];
const cronKeys = [
  'id',
  'command',
  'schedule',
  'name',
  'labels',
  'sub_id',
  'extra_schedules',
  'task_before',
  'task_after',
  'status',
  'log_path',
  'pid',
  'last_running_time',
  'last_execution_time',
];
function pick(item, keys) {
  return Object.fromEntries(
    keys.filter((key) => item?.[key] != null).map((key) => [key, item[key]]),
  );
}
function project(row, cron) {
  if (row == null) return null;
  const result = pick(row, cron ? cronKeys : envKeys);
  if (cron) {
    result.labels ??= [];
    result.extra_schedules ??= [];
  } else result.remarks ??= '';
  // grpc-js returned int64 fields as decimal strings.
  for (const key of ['position', 'last_running_time', 'last_execution_time']) {
    if (result[key] != null) result[key] = String(result[key]);
  }
  return result;
}
function invalid(key) {
  return { code: 400, message: key + ' parameter is required' };
}

module.exports = async function scriptApi(name, p = {}) {
  const id = Number(p.id);
  const search = '?searchValue=' + encodeURIComponent(p.searchValue || '');
  const cron = name.includes('Cron');
  const base = cron ? '/api/crons' : '/api/envs';
  let r;
  switch (name) {
    case 'getEnvs':
    case 'getCrons':
      r = await request('GET', base + search);
      if (cron && r.code === 200) r.data = r.data.data;
      break;
    case 'getEnvById':
    case 'getCronById':
      if (!Number.isSafeInteger(id) || !id) return invalid('id');
      r = await request('GET', base + '/' + id);
      if (cron && r.code === 500 && /not found/i.test(r.message)) r.code = 404;
      break;
    case 'getCronDetail':
      if (!p.log_path) return { code: 400, message: 'log_path is required' };
      r = await request(
        'GET',
        base + '/detail?log_path=' + encodeURIComponent(p.log_path),
      );
      break;
    case 'createEnv':
      r = await request('POST', base, p.envs);
      break;
    case 'updateEnv':
      if (!p.env?.id) return invalid('id');
      r = await request(
        'PUT',
        base,
        pick(p.env, ['id', 'name', 'value', 'remarks']),
      );
      break;
    case 'moveEnv':
      if (!Number.isSafeInteger(id) || !id) return invalid('id');
      r = await request('PUT', base + '/' + id + '/move', {
        fromIndex: p.fromIndex ?? 0,
        toIndex: p.toIndex ?? 0,
      });
      break;
    case 'createCron':
      r = await request('POST', base, pick(p, cronKeys.slice(1, 9)));
      break;
    case 'updateCron': {
      if (!Number.isSafeInteger(id) || !id) return invalid('id');
      // The HTTP editor accepts a full definition. Preserve omitted fields from partial API updates.
      const current = await request('GET', base + '/' + id);
      if (current.code !== 200) return current;
      const fields = [
        'id',
        'name',
        'schedule',
        'command',
        'labels',
        'sub_id',
        'extra_schedules',
        'task_before',
        'task_after',
        'work_dir',
        'log_name',
        'allow_multiple_instances',
        'skip_if_pending',
        'max_queue_wait',
        'catchup_seconds',
      ];
      r = await request('PUT', base, {
        ...pick(current.data, fields),
        ...pick(p, cronKeys.slice(0, 9)),
        id,
      });
      break;
    }
    case 'deleteEnvs':
    case 'deleteCrons':
    case 'disableEnvs':
    case 'disableCrons':
    case 'enableEnvs':
    case 'enableCrons':
    case 'runCrons':
    case 'updateEnvNames': {
      if (!Array.isArray(p.ids) || !p.ids.length) return invalid('ids');
      const action = name.replace(/(Crons|Envs)$/, '');
      if (action === 'delete') r = await request('DELETE', base, p.ids);
      else if (action === 'updateEnvNames')
        r = await request('PUT', base + '/name', { ids: p.ids, name: p.name });
      else r = await request('PUT', base + '/' + action, p.ids);
      return r.code === 200 ? { code: 200 } : r;
    }
    case 'systemNotify':
      if (typeof p.notificationInfo?.type === 'number') {
        const modes =
          'gotify goCqHttpBot serverChan pushDeer bark chat telegramBot dingtalkBot weWorkBot weWorkApp aibotk iGot pushPlus wePlusBot email pushMe feishu webhook chronocat ntfy wxPusherBot wxPusherSpt wpush opush meowpush'.split(
            ' ',
          );
        const type = modes[p.notificationInfo.type];
        if (!type) return { code: 400, message: 'Invalid notification type' };
        p = { ...p, notificationInfo: { ...p.notificationInfo, type } };
      }
      return request('POST', '/script/notify', p);
    case 'recordNotifyLog':
      return request('POST', '/script/audit', p, 5000);
    default:
      throw new Error('Unknown task API method');
  }
  if (r.code !== 200) return r;
  return {
    code: 200,
    data: Array.isArray(r.data)
      ? r.data.map((row) => project(row, cron))
      : project(r.data, cron),
  };
};
