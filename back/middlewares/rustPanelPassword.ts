import http from 'node:http';
import config from '../config';
import { verifyPassword } from '../shared/password';

export function verifyPanelPassword(
  password: string,
  stored: string,
): Promise<boolean> {
  const socketPath =
    !config.isDevelopment && process.env.QL_EXPERIMENTAL_RUST_HTTP_SOCKET;
  if (!socketPath) return verifyPassword(password, stored);
  return new Promise((resolve, reject) => {
    const unavailable = () =>
      reject(
        Object.assign(new Error('Rust credential service unavailable'), {
          status: 503,
        }),
      );
    const request = http.request(
      {
        socketPath,
        path: '/panel/v1/password/check',
        method: 'POST',
        headers: { 'content-type': 'application/json' },
      },
      (response) => {
        response.on('error', unavailable);
        response.on('end', () => {
          if (response.statusCode === 204) return resolve(true);
          if (response.statusCode === 401) return resolve(false);
          unavailable();
        });
        response.resume();
      },
    );
    request.on('error', unavailable);
    request.setTimeout(5000, () =>
      request.destroy(new Error('Rust credential service timeout')),
    );
    // Node's verifier compares UTF-8 bytes, including its replacement of lone surrogates.
    request.end(
      JSON.stringify({
        password: Buffer.from(password).toString(),
        stored: Buffer.from(stored).toString(),
      }),
    );
  });
}
