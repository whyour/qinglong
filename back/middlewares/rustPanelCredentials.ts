import { LoginThrottle } from '../shared/loginThrottle';
import http from 'node:http';
import { createHash } from 'node:crypto';
import jwt from 'jsonwebtoken';
import { authenticator } from '@otplib/preset-default';
import config from '../config';

// Use the same duration grammar and rounding as jsonwebtoken, including unitless milliseconds.
const milliseconds: (value: string) => number | undefined = require('ms');

export function panelCredentialSocket() {
  return !config.isDevelopment && process.env.QL_EXPERIMENTAL_RUST_HTTP_SOCKET;
}

function unavailable() {
  return Object.assign(new Error('Rust credential service unavailable'), {
    status: 503,
  });
}

function post(
  socketPath: string,
  path: string,
  payload: object,
): Promise<{ status: number; body: string }> {
  return new Promise((resolve, reject) => {
    const fail = () => reject(unavailable());
    const req = http.request(
      {
        socketPath,
        method: 'POST',
        path,
        headers: { 'content-type': 'application/json' },
      },
      (res) => {
        const chunks: Buffer[] = [];
        let size = 0;
        res.on('error', fail);
        res.on('data', (chunk: Buffer) => {
          size += chunk.length;
          if (size > 4096) return res.destroy(unavailable());
          chunks.push(chunk);
        });
        res.on('end', () =>
          resolve({
            status: res.statusCode || 0,
            body: Buffer.concat(chunks).toString(),
          }),
        );
      },
    );
    req.on('error', fail);
    req.setTimeout(5000, () => req.destroy(unavailable()));
    req.end(JSON.stringify(payload));
  });
}

export async function issuePanelToken(
  data: string,
  expiresIn: string,
): Promise<string> {
  const socket = panelCredentialSocket();
  if (!socket)
    return jwt.sign({ data }, config.jwt.secret, {
      expiresIn,
      algorithm: 'HS384',
    });
  const duration = milliseconds(expiresIn);
  if (duration === undefined) throw new Error('Invalid JWT expiry');
  const iat = Math.floor(Date.now() / 1000);
  const exp = Math.floor(iat + duration / 1000);
  const reply = await post(socket, '/panel/v1/session/issue', {
    data,
    iat,
    exp,
  });
  if (reply.status !== 200) throw unavailable();
  // Never persist an unusable session if the sidecar was started with a different secret.
  try {
    const claims = jwt.verify(reply.body, config.jwt.secret, {
      algorithms: ['HS384'],
      ignoreExpiration: true,
    });
    if (
      typeof claims !== 'string' &&
      claims.data === data &&
      claims.iat === iat &&
      claims.exp === exp
    )
      return reply.body;
  } catch {}
  throw unavailable();
}

export async function verifyPanelTotp(
  code: string,
  secret: string,
): Promise<boolean> {
  const socket = panelCredentialSocket();
  if (!socket) return authenticator.verify({ token: code, secret });
  // Preserve the installed preset's decoding and short-key padding for imported secrets.
  const options = authenticator.allOptions();
  const hex = options.createHmacKey(
    options.algorithm,
    authenticator.decode(secret),
    options.encoding,
  );
  if (!/^[0-9]{6}$/.test(code) || code.length !== 6) return false;
  const bytes = Buffer.from(hex, 'hex');
  // HMAC-SHA1 prehashes keys longer than its 64-byte block.
  const key =
    bytes.length > 64 ? createHash('sha1').update(bytes).digest() : bytes;
  const reply = await post(socket, '/panel/v1/totp/check', {
    code,
    key: Array.from(key),
    counter: Math.floor(options.epoch / (options.step * 1000)),
  });
  if (reply.status === 204) return true;
  if (reply.status === 401) return false;
  throw unavailable();
}

// Transfer only token values from the device being logged out. The writer owns
// the original records and retains metadata that neither runtime recognizes.
export async function selectPanelRevocations(
  legacy: string,
  sessions: string[],
  target: string,
): Promise<{ clearLegacy: boolean; remove: Set<number> }> {
  const socket = panelCredentialSocket();
  const payload = { target, legacy, sessions };
  // Over-sized imported device histories can exceed the private socket body limit.
  // Keep their original in-process comparison, including strict string equality.
  if (
    !socket ||
    sessions.length > 256 ||
    Buffer.byteLength(JSON.stringify(payload)) > 32 * 1024
  ) {
    const remove = new Set<number>();
    sessions.forEach((token, i) => {
      if (token === target) remove.add(i);
    });
    return { clearLegacy: legacy === target, remove };
  }
  const reply = await post(socket, '/panel/v1/session/revoke', payload);
  if (reply.status !== 200) throw unavailable();
  let selection;
  try {
    selection = JSON.parse(reply.body);
  } catch {
    throw unavailable();
  }
  if (
    !selection ||
    selection.clearLegacy !== (legacy === target) ||
    !Array.isArray(selection.remove)
  )
    throw unavailable();
  const remove = new Set<number>(selection.remove);
  if (
    remove.size !== selection.remove.length ||
    sessions.some((value, index) => (value === target) !== remove.has(index)) ||
    selection.remove.some(
      (i: number) =>
        !Number.isInteger(i) ||
        i < 0 ||
        i >= sessions.length ||
        sessions[i] !== target,
    )
  )
    throw unavailable();
  return { clearLegacy: selection.clearLegacy, remove };
}

type ThrottleRequest =
  | { op: 'retryAfter' | 'fail'; source: string; now: number }
  | { op: 'reset'; source: string }
  | { op: 'clear' };

// The Node and Rust panel modes each have one owner of the source history.
// An unavailable Rust owner must never grant a fresh local retry budget.
export class PanelLoginThrottle {
  private local = new LoginThrottle();

  private async apply(request: ThrottleRequest): Promise<number> {
    const socket = panelCredentialSocket();
    if (!socket) {
      switch (request.op) {
        case 'retryAfter':
          return this.local.retryAfter(request.source, request.now);
        case 'fail':
          return this.local.fail(request.source, request.now);
        case 'reset':
          this.local.reset(request.source);
          return 0;
        case 'clear':
          this.local.clear();
          return 0;
      }
    }
    const response = await post(socket, '/panel/v1/login/throttle', request);
    if (response.status !== 200 || !/^(0|[1-9]\d*)$/.test(response.body))
      throw unavailable();
    const value = Number(response.body);
    if (
      !Number.isSafeInteger(value) ||
      (request.op === 'fail' && (value < 1 || value > 6)) ||
      ((request.op === 'clear' || request.op === 'reset') && value !== 0)
    )
      throw unavailable();
    return value;
  }

  retryAfter(source: string, now: number) {
    return this.apply({ op: 'retryAfter', source, now });
  }
  fail(source: string, now: number) {
    return this.apply({ op: 'fail', source, now });
  }
  reset(source: string) {
    return this.apply({ op: 'reset', source });
  }
  clear() {
    return this.apply({ op: 'clear' });
  }
}
