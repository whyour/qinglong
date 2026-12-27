import type { RequestHandler } from 'express';
import { UnauthorizedError } from 'express-jwt';
import http from 'http';
import { getPlatform, getToken } from '../config/util';

// This allowlist is deliberately separate from the unauthenticated shadow API.
const routes = new Map([
  ['/api/apps', '/panel/v1/apps'],
  ['/api/apps/', '/panel/v1/apps'],
  ['/api/user/ip-blacklist', '/panel/v1/user/ip-blacklist'],
  ['/api/user/ip-blacklist/', '/panel/v1/user/ip-blacklist'],
  ['/api/user/notification', '/panel/v1/user/notification'],
  ['/api/user/notification/', '/panel/v1/user/notification'],
  ['/api/user', '/panel/v1/user'],
  ['/api/user/', '/panel/v1/user'],
  ['/api/crons/views', '/panel/v1/crons/views'],
  ['/api/crons/views/', '/panel/v1/crons/views'],
]);

export function rustPanelReads(
  socketPath: string,
  nodeAuth: RequestHandler,
  publicPaths: readonly string[],
): RequestHandler {
  return (req, res, next) => {
    if (
      !req.path.startsWith('/api/') ||
      req.path !== req.path.toLowerCase() ||
      publicPaths.includes(req.path)
    ) {
      return nodeAuth(req, res, next);
    }
    const read =
      (req.method === 'GET' || req.method === 'HEAD') && routes.get(req.path);
    const path = read || '/panel/v1/session';
    // express-jwt uses originalUrl for its exclusions. After a base URL
    // rewrite, Node verifies the normalized legacy session token instead.
    const token = req.originalUrl.startsWith('/api/')
      ? undefined
      : getToken(req);
    const authorization =
      token === undefined
        ? req.headers.authorization
        : token && 'Bearer ' + token;
    const headers = {
      authorization: authorization || '',
      'user-agent': req.headers['user-agent'] || '',
    };
    let decided = false;
    const unavailable = () => {
      if (!decided && !res.destroyed && !res.headersSent) {
        decided = true;
        next(
          Object.assign(new Error('Rust panel read unavailable'), {
            status: 503,
          }),
        );
      }
    };
    // Fetch GET for HEAD as well so Express computes the same entity headers.
    const upstream = http.get({ socketPath, path, headers }, (reply) => {
      if (decided || res.destroyed) {
        reply.resume();
        return;
      }
      const status = reply.statusCode;
      if (!read && status === 204) {
        req.platform = getPlatform(req.headers['user-agent'] || '');
        decided = true;
        reply.resume();
        return next();
      }
      if (read && status === 500) {
        decided = true;
        reply.resume();
        return next(new Error('Rust panel database read failed'));
      }
      if (status === 401) {
        decided = true;
        reply.resume();
        const reason = reply.headers['x-ql-auth-error'];
        const code =
          reason === 'credentials_required' ||
          reason === 'credentials_bad_scheme'
            ? reason
            : 'invalid_token';
        return next(new UnauthorizedError(code, { message: code }));
      }
      if (
        !read ||
        status !== 200 ||
        !reply.headers['content-type']?.startsWith('application/json')
      ) {
        reply.resume();
        return unavailable();
      }
      const chunks: Buffer[] = [];
      reply.on('data', (chunk: Buffer) => chunks.push(chunk));
      reply.once('error', unavailable);
      reply.once('end', () => {
        if (decided || res.destroyed) return;
        decided = true;

        res.type('application/json').send(Buffer.concat(chunks));
      });
    });
    upstream.setTimeout(5000, () =>
      upstream.destroy(new Error('Rust panel timeout')),
    );
    upstream.once('error', unavailable);
    res.once('close', () => upstream.destroy());
  };
}
