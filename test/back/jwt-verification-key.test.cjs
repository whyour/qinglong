const assert = require('node:assert/strict');
const test = require('node:test');
const path = require('node:path');
const crypto = require('node:crypto');
const jwt = require('jsonwebtoken');
const express = require('express');
const { expressjwt } = require('express-jwt');
const load = require('../helpers/load-security-module.cjs');
const keyFile = path.join(__dirname, '../../back/shared/jwtKey.ts');

test('repeated verification reuses parsed key material and a changed secret replaces the single entry', () => {
  let parses = 0;
  const { jwtVerificationKey } = load(keyFile, {
    crypto: {
      ...crypto,
      createPublicKey(...args) {
        parses++;
        return crypto.createPublicKey(...args);
      },
    },
  });
  const first = jwtVerificationKey('密钥-α');
  const value = jwt.sign({}, '密钥-α', {
    algorithm: 'HS384',
    expiresIn: '1h',
  });
  for (let i = 0; i < 8; i++) {
    assert.strictEqual(jwtVerificationKey('密钥-α'), first);
    jwt.verify(value, jwtVerificationKey('密钥-α'), { algorithms: ['HS384'] });
  }
  assert.equal(parses, 1);
  const changed = jwtVerificationKey('replacement');
  assert.throws(() => jwt.verify(value, changed, { algorithms: ['HS384'] }));
  assert.notStrictEqual(jwtVerificationKey('密钥-α'), first);
  assert.equal(parses, 3);
});

test('preparing a key preserves rejection of empty keys and asymmetric key confusion', () => {
  const { jwtVerificationKey } = load(keyFile);
  const emptySigned = jwt.sign({}, crypto.createSecretKey(Buffer.alloc(0)), {
    algorithm: 'HS384',
    expiresIn: '1h',
  });
  assert.equal(jwtVerificationKey(''), '');
  assert.throws(() =>
    jwt.verify(emptySigned, jwtVerificationKey(''), { algorithms: ['HS384'] }),
  );
  const { publicKey } = crypto.generateKeyPairSync('rsa', {
    modulusLength: 2048,
  });
  const pem = publicKey.export({ type: 'spki', format: 'pem' });
  const confused = jwt.sign({}, crypto.createSecretKey(Buffer.from(pem)), {
    algorithm: 'HS384',
    expiresIn: '1h',
  });
  assert.equal(jwtVerificationKey(pem).type, 'public');
  for (const key of [pem, jwtVerificationKey(pem)])
    assert.throws(() => jwt.verify(confused, key, { algorithms: ['HS384'] }));
});

test('a cached key does not cache signature, expiration, nbf or session membership decisions', () => {
  const { isValidToken } = load(
    path.join(__dirname, '../../back/shared/auth.ts'),
  );
  const secret = 'cached-key-policy';
  const valid = jwt.sign({}, secret, { algorithm: 'HS384', expiresIn: '1h' });
  const record = { tokens: { desktop: [{ value: valid }] } };
  assert.equal(isValidToken(record, valid, 'desktop', secret), true);
  for (const value of [
    jwt.sign({}, secret, { algorithm: 'HS384', expiresIn: -1 }),
    jwt.sign({ nbf: Math.floor(Date.now() / 1000) + 60 }, secret, {
      algorithm: 'HS384',
      expiresIn: '1h',
    }),
    jwt.sign({}, secret, { algorithm: 'HS256', expiresIn: '1h' }),
    jwt.sign({}, 'other', { algorithm: 'HS384', expiresIn: '1h' }),
    jwt.sign({}, secret, { algorithm: 'HS384' }),
    valid.slice(0, -8) + 'tampered',
  ]) {
    assert.equal(
      isValidToken({ token: value }, value, 'desktop', secret),
      false,
    );
  }
  record.tokens.desktop[0].expiration = 1;
  assert.equal(isValidToken(record, valid, 'desktop', secret), false);
  delete record.tokens.desktop[0].expiration;
  record.tokens.desktop = [];
  assert.equal(isValidToken(record, valid, 'desktop', secret), false);
});

test('Express and the shared verifier keep live revocation checks when key objects are reused', async (t) => {
  const { jwtVerificationKey } = load(keyFile);
  const { isValidToken } = load(
    path.join(__dirname, '../../back/shared/auth.ts'),
  );
  const secret = 'http-key-reuse';
  const value = jwt.sign({}, secret, { algorithm: 'HS384', expiresIn: '1h' });
  let record = { token: value };
  const app = express();
  app.use(
    expressjwt({ secret: jwtVerificationKey(secret), algorithms: ['HS384'] }),
  );
  app.get('/', (req, res) =>
    res.sendStatus(
      isValidToken(record, req.get('Authorization').slice(7), 'desktop', secret)
        ? 200
        : 401,
    ),
  );
  app.use((err, req, res, next) => res.sendStatus(err.status || 500));
  const server = app.listen(0, '127.0.0.1');
  await new Promise((resolve) => server.once('listening', resolve));
  t.after(() => new Promise((resolve) => server.close(resolve)));
  const url = `http://127.0.0.1:${server.address().port}/`;
  const request = (token) =>
    fetch(url, { headers: { Authorization: `Bearer ${token}` } });
  for (let i = 0; i < 3; i++) assert.equal((await request(value)).status, 200);
  record = { token: '' };
  assert.equal((await request(value)).status, 401);
  record = { token: value };
  assert.equal((await request(value)).status, 200);
  assert.equal(
    (await request(jwt.sign({}, 'wrong', { algorithm: 'HS384' }))).status,
    401,
  );
});
