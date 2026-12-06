const test = require('node:test');
const assert = require('node:assert/strict');
const jwt = require('jsonwebtoken');
const { expressjwt } = require('express-jwt');
const { requestJwtOptions } = require('../../back/shared/requestJwt');
const { isValidToken } = require('../../back/shared/auth');

const secret = 'request-proof-test-key';
const sign = (payload = {}, options = {}) =>
  jwt.sign(
    payload,
    secret,
    Object.fromEntries(
      Object.entries({
        algorithm: 'HS384',
        expiresIn: '1h',
        ...options,
      }).filter(([, value]) => value !== undefined),
    ),
  );
const request = (token) => ({
  method: 'GET',
  headers: { authorization: `Bearer ${token}` },
});
const verify = (req, options = requestJwtOptions(secret)) =>
  new Promise((resolve, reject) => {
    expressjwt(options)(req, {}, (error) =>
      error ? reject(error) : resolve(),
    );
  });
function countVerifications(t) {
  const original = jwt.verify;
  let calls = 0;
  t.mock.method(jwt, 'verify', function (...args) {
    calls++;
    return original.apply(this, args);
  });
  return () => calls;
}

test('each protected request verifies its signature once and still reads current session membership', async (t) => {
  const count = countVerifications(t);
  const value = sign();
  for (const info of [
    { token: value },
    { tokens: { desktop: value } },
    { tokens: { desktop: [{ value }] } },
  ]) {
    const before = count();
    const req = request(value);
    await verify(req);
    assert.equal(isValidToken(info, value, 'desktop', secret, req), true);
    assert.equal(count() - before, 1);
  }
  const req = request(value);
  const info = { tokens: { desktop: [{ value }] } };
  await verify(req);
  info.tokens.desktop = [];
  assert.equal(isValidToken(info, value, 'desktop', secret, req), false);
  assert.equal(count(), 4);
});

test('proof is request-bound, consumed once, and never bypasses platform or server-side expiry', async (t) => {
  const count = countVerifications(t);
  const value = sign();
  const info = { tokens: { desktop: [{ value }] } };
  const req = request(value);
  await verify(req);
  assert.equal(isValidToken(info, value, 'desktop', secret, { ...req }), true);
  assert.equal(count(), 2, 'a copied request needs its own verification');
  assert.equal(isValidToken(info, value, 'desktop', secret, req), true);
  assert.equal(count(), 2);
  assert.equal(isValidToken(info, value, 'desktop', secret, req), true);
  assert.equal(count(), 3, 'a consumed proof cannot be reused');
  const otherPlatform = request(value);
  await verify(otherPlatform);
  assert.equal(
    isValidToken(info, value, 'mobile', secret, otherPlatform),
    false,
  );
  const expiredSession = request(value);
  await verify(expiredSession);
  info.tokens.desktop[0].expiration = 1;
  assert.equal(
    isValidToken(info, value, 'desktop', secret, expiredSession),
    false,
  );
});

test('expiration and nbf are checked again after loading session state, including a clock correction', async (t) => {
  const seconds = 1_800_000_000;
  let now = seconds * 1000;
  t.mock.method(Date, 'now', () => now);
  const expired = sign({ exp: seconds + 1 }, { expiresIn: undefined });
  const req = request(expired);
  await verify(req);
  now += 1000;
  assert.equal(
    isValidToken({ token: expired }, expired, 'desktop', secret, req),
    false,
  );
  const notBefore = sign({ nbf: seconds + 1 });
  const early = request(notBefore);
  await verify(early);
  now = seconds * 1000;
  assert.equal(
    isValidToken({ token: notBefore }, notBefore, 'desktop', secret, early),
    false,
  );
  const fractional = sign({ exp: seconds + 0.5 }, { expiresIn: undefined });
  const fractionalRequest = request(fractional);
  await verify(fractionalRequest);
  now += 900;
  assert.equal(
    isValidToken(
      { token: fractional },
      fractional,
      'desktop',
      secret,
      fractionalRequest,
    ),
    true,
    'preserve jsonwebtoken current-second rounding',
  );
});

test('key changes and token changes require a new signature verification', async (t) => {
  const count = countVerifications(t);
  const value = sign({ subject: 'original' });
  const req = request(value);
  await verify(req);
  assert.equal(
    isValidToken({ token: value }, value, 'desktop', 'rotated-key', req),
    false,
  );
  assert.equal(count(), 2);
  const second = sign({ subject: 'replacement' });
  const changed = request(value);
  await verify(changed);
  changed.headers.authorization = `Bearer ${second}`;
  assert.equal(
    isValidToken({ token: second }, second, 'desktop', secret, changed),
    true,
  );
  assert.equal(count(), 4);
});

test('changing the header during verification cannot bind a valid proof to an invalid token', async (t) => {
  const count = countVerifications(t);
  const value = sign();
  const tampered = value.slice(0, -8) + 'invalid!';
  const req = request(value);
  const options = requestJwtOptions(secret);
  const getKey = options.secret;
  options.secret = (current, decoded) => {
    const key = getKey(current, decoded);
    current.headers.authorization = `Bearer ${tampered}`;
    return key;
  };
  await verify(req, options);
  assert.equal(
    isValidToken({ token: tampered }, tampered, 'desktop', secret, req),
    false,
  );
  assert.equal(count(), 2);
});

test('unverified, malformed and missing-expiration credentials cannot gain trust from req.auth', async () => {
  for (const value of [
    sign({}, { algorithm: 'HS256' }),
    jwt.sign({}, 'wrong-key', { algorithm: 'HS384', expiresIn: '1h' }),
    sign({}, { expiresIn: -1 }),
    sign({ nbf: Math.floor(Date.now() / 1000) + 60 }),
    'malformed',
  ]) {
    const req = request(value);
    req.auth = { exp: Number.MAX_SAFE_INTEGER };
    await assert.rejects(verify(req));
    assert.equal(
      isValidToken({ token: value }, value, 'desktop', secret, req),
      false,
    );
  }
  const noExpiration = jwt.sign({}, secret, { algorithm: 'HS384' });
  const req = request(noExpiration);
  await verify(req);
  assert.equal(
    isValidToken({ token: noExpiration }, noExpiration, 'desktop', secret, req),
    false,
  );
  const valid = sign();
  assert.equal(
    isValidToken({ token: valid }, valid, 'desktop', secret),
    true,
    'non-HTTP and whitelist paths still verify normally',
  );
});
