const test = require('node:test');
const assert = require('node:assert/strict');
const express = require('express');
const { rateLimit } = require('express-rate-limit');
const load = require('../helpers/load-security-module.cjs');

test('only bridge authentication failures count against the per-IP limit', async (t) => {
  const app = express();
  let forwarded = 0;
  const loader = load('back/loaders/express.ts', {
    '../config': {
      rootPath: __dirname,
      uploadPath: __dirname,
      api: { prefix: '/api' },
      apiWhiteList: [],
      jwt: { secret: 'test' },
    },
    '../api': () => express.Router(),
    '../config/util': {},
    '../config/serverEnv': { serveEnv: (_req, res) => res.end() },
    '../shared/store': {},
    '../shared/auth': {},
    '../shared/i18n': { t: (s) => s },
    './logger': { error() {} },
    'express-rate-limit': {
      rateLimit(options) {
        assert.equal(options.limit, 600);
        assert.equal(options.windowMs, 60_000);
        return rateLimit({ ...options, limit: 2 });
      },
    },
    '../middlewares/rustPanelReads': {
      rustPanelReads: () => (req, res) => {
        forwarded++;
        res.sendStatus(
          req.path === '/api/bad' ? 401 : req.path === '/open/bad' ? 403 : 200,
        );
      },
    },
  }).default;
  const previous = process.env.QL_EXPERIMENTAL_RUST_HTTP_SOCKET;
  try {
    process.env.QL_EXPERIMENTAL_RUST_HTTP_SOCKET = 'test-only';
    loader({ app });
  } finally {
    if (previous === undefined)
      delete process.env.QL_EXPERIMENTAL_RUST_HTTP_SOCKET;
    else process.env.QL_EXPERIMENTAL_RUST_HTTP_SOCKET = previous;
  }
  const server = app.listen(0, '127.0.0.1');
  t.after(() => new Promise((resolve) => server.close(resolve)));
  await require('node:events').once(server, 'listening');
  const url = 'http://127.0.0.1:' + server.address().port;
  for (const [path, status] of [
    ['/api/bad', 401],
    ['/api/user', 200],
    ['/api/user', 200],
    ['/open/bad', 403],
    ['/api/bad', 429],
    ['/dashboard', 200],
  ]) {
    const res = await fetch(url + path);
    assert.equal(res.status, status, path);
    if (status === 429) assert.equal((await res.json()).code, 429);
    else await res.text();
  }
  assert.equal(forwarded, 5);
});
