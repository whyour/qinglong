// Production bridge. Express authenticates first. Only the selected cron
// namespace crosses the loopback connection, and writes are never retried.
import { spawn, type ChildProcess } from 'node:child_process';
import { createInterface } from 'node:readline';
import { request } from 'node:http';
import path from 'node:path';
import type { RequestHandler } from 'express';
import config from '../../config';

export const nativeStartup = process.env.QL_RUST_STARTUP === '1';
let worker: ChildProcess | undefined;
let port: number | undefined;
let failures = 0;

export async function nativeHealthy(): Promise<boolean> {
  const current = worker;
  const active = port;
  if (!active || !current) return false;
  return new Promise<boolean>((resolve) => {
    const probe = request(
      {
        host: '127.0.0.1',
        port: active,
        path: '/api/health',
        method: 'GET',
        agent: false,
      },
      (response) => {
        response.resume();
        resolve(response.statusCode === 200 && worker === current);
      },
    );
    probe.setTimeout(2000, () => probe.destroy());
    probe.once('close', () => resolve(false));
    probe.once('error', () => resolve(false));
    probe.end();
  });
}

// Called only after the task environment and dependencies are both ready.
// The same boot ID and startup boundary survive child and HTTP worker restarts.
export function startNativeScheduler() {
  if (!nativeStartup || worker) return;
  const binary =
    process.env.QL_RUST_BIN ||
    path.join(config.rootPath, 'bin/qinglong-runtime-shadow');
  if (
    !path.isAbsolute(binary) ||
    !process.env.QL_RUST_BOOT_ID ||
    !process.env.QL_RUST_START_AT
  ) {
    throw new Error('Missing native scheduler entrypoint configuration');
  }
  const child = spawn(
    binary,
    ['--http', path.join(config.dbPath, 'database.sqlite'), '0'],
    {
      env: {
        ...process.env,
        QL_DIR: config.rootPath,
        QL_DATA_DIR: config.dataPath,
        JWT_SECRET: config.jwt.secret,
        QlBaseUrl: '/',
        QL_RUST_PARENT_PID: String(process.pid),
        QL_SCHEDULER: 'node',
        QL_RUST_SCHEDULER: 'native',
        QL_RUST_CRON_IDS: 'all',
        QL_RUST_DURABLE: '1',
        QL_RUST_CRON_HANDOFF: 'standalone',
      },
      stdio: ['ignore', 'pipe', 'inherit'],
    },
  );
  worker = child;
  const output = createInterface({ input: child.stdout });
  output.once('line', (line) => {
    const match = /^127\.0\.0\.1:(\d+)$/.exec(line);
    if (!match || Number(match[1]) > 65535) {
      child.kill('SIGKILL');
      return;
    }
    if (worker === child) port = Number(match[1]);
  });
  child.on('error', (error) =>
    console.error('[scheduler] launch failed', error.message),
  );
  child.once('close', () => {
    if (worker !== child) return;
    worker = undefined;
    port = undefined;
    const delay = Math.min(10000, 500 * 2 ** Math.min(failures++, 5));
    console.error(
      '[scheduler] native scheduler stopped; retrying in %d ms',
      delay,
    );
    setTimeout(startNativeScheduler, delay).unref();
  });
  const stable = setTimeout(() => {
    if (worker === child) failures = 0;
  }, 60000);
  stable.unref();
  child.once('close', () => clearTimeout(stable));
}

export const nativeCrons: RequestHandler = (req, res) => {
  const unavailable = () => {
    if (!res.headersSent)
      res.status(503).json({ code: 503, message: 'Scheduler is recovering' });
    else res.destroy();
  };
  if (!port) return unavailable();
  const original = req.originalUrl.split('?')[0];
  const prefix =
    config.baseUrl && original.startsWith(config.baseUrl + '/')
      ? config.baseUrl
      : '';
  const namespace = original.slice(prefix.length).startsWith('/open/')
    ? '/open'
    : '/api';
  const suffix = req.url.replace(/^\/(?=\?|$)/, '');
  const body =
    req.method === 'GET' || req.method === 'HEAD'
      ? undefined
      : JSON.stringify(req.body);
  const headers: Record<string, string> = {};
  for (const key of [
    'authorization',
    'user-agent',
    'accept-language',
    'x-platform',
    'idempotency-key',
  ]) {
    const value = req.get(key);
    if (value) headers[key] = value;
  }
  if (body !== undefined) {
    headers['content-type'] = 'application/json';
    headers['content-length'] = String(Buffer.byteLength(body));
  }
  const upstream = request(
    {
      host: '127.0.0.1',
      port,
      method: req.method,
      path: namespace + '/crons' + suffix,
      headers,
      agent: false,
    },
    (reply) => {
      res.status(reply.statusCode || 503);
      for (const name of [
        'content-type',
        'content-disposition',
        'cache-control',
      ]) {
        const value = reply.headers[name];
        if (value) res.setHeader(name, value);
      }
      reply.on('error', unavailable);
      reply.pipe(res);
    },
  );
  req.once('aborted', () => upstream.destroy());
  upstream.setTimeout(30000, () => upstream.destroy());
  upstream.once('error', unavailable);
  upstream.end(body);
};
