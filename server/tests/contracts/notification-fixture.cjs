const assert = require('node:assert/strict');
const { once } = require('node:events');
const { createHmac } = require('node:crypto');
const fs = require('node:fs');
const http = require('node:http');
const https = require('node:https');
const tls = require('node:tls');
const path = require('node:path');
const dns = require('node:dns/promises');

const fixed = [
  'sctapi.ftqq.com',
  '42.push.ft07.com',
  '11.max.ft07.com',
  'oapi.dingtalk.com',
  'api-bot.aibotk.com',
  'push.hellyw.com',
  'www.pushplus.plus',
  'www.weplusbot.com',
  'wxpusher.zjiecode.com',
  'api.wpush.cn',
  'send.meowpush.com',
  'smtp.qq.com',
];
const secret = 'fixture-signature';
const signature = (key, input) =>
  createHmac('sha256', key).update(input).digest('base64');

function requests(req, data) {
  const url = new URL(req.url, 'https://' + req.headers.host);
  let body = data;
  const headers = {};
  for (const k of [
    'content-type',
    'authorization',
    'actions',
    'priority',
    'title',
    'icon',
    'x-test',
  ])
    if (req.headers[k]) headers[k] = req.headers[k];
  if (headers['content-type'] === 'application/json') body = JSON.parse(data);
  if (headers['content-type']?.startsWith('multipart/form-data')) {
    const boundary = headers['content-type'].split('boundary=')[1];
    headers['content-type'] = 'multipart/form-data';
    body = data.split(boundary).join('BOUNDARY').trim();
  }
  if (url.hostname === 'oapi.dingtalk.com') {
    const ts = url.searchParams.get('timestamp');
    assert.equal(
      url.searchParams.get('sign'),
      signature(secret, ts + '\n' + secret),
    );
    url.searchParams.delete('timestamp');
    url.searchParams.delete('sign');
  }
  if (url.pathname === '/lark') {
    assert.equal(body.sign, signature(body.timestamp + '\n' + secret, ''));
    delete body.timestamp;
    delete body.sign;
  }
  return {
    method: req.method,
    host: url.hostname,
    path: url.pathname + url.search,
    headers,
    body,
  };
}

function smtp(socket, received) {
  let buffer = '',
    data = false,
    auth = false,
    mail = [],
    to = [];
  socket.setEncoding('utf8');
  const reply = (s) => socket.write(s + '\r\n');
  reply('220 localhost ESMTP fixture');
  socket.on('data', (chunk) => {
    buffer += chunk;
    while (buffer.includes('\r\n')) {
      const end = buffer.indexOf('\r\n');
      const line = buffer.slice(0, end);
      buffer = buffer.slice(end + 2);
      if (data) {
        if (line !== '.') {
          mail.push(line);
          continue;
        }
        const text = mail.join('\r\n');
        const [headers, body] = text.split('\r\n\r\n');
        const encoded = headers.match(/content-transfer-encoding: base64/i);
        received.push({
          to,
          html: encoded ? Buffer.from(body, 'base64').toString() : body.trim(),
        });
        data = false;
        reply('250 delivered');
      } else if (line.startsWith('EHLO'))
        reply('250-localhost\r\n250 AUTH PLAIN');
      else if (line === 'AUTH PLAIN') {
        auth = true;
        reply('334 ');
      } else if (auth || line.startsWith('AUTH PLAIN ')) {
        auth = false;
        reply('235 authenticated');
      } else if (line.startsWith('RCPT TO:')) {
        to.push(line.slice(8).trim());
        reply('250 OK');
      } else if (line === 'DATA') {
        data = true;
        reply('354 send');
      } else if (line === 'QUIT') {
        reply('221 closing');
        socket.end();
      } else reply('250 OK');
    }
  });
}

module.exports = async (t) => {
  const received = [];
  const errors = [];
  const servers = [];
  let hold;
  const handler = async (req, res) => {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    try {
      received.push(requests(req, Buffer.concat(chunks).toString()));
    } catch (error) {
      errors.push(error);
      res.writeHead(500).end();
      return;
    }
    if (req.url === '/slow' && hold) {
      const release = hold;
      hold = null;
      release(res);
      return;
    }
    if (req.url === '/reject') {
      res.writeHead(500).end('{}');
      return;
    }
    if (req.url === '/closed') {
      req.socket.destroy();
      return;
    }
    if (req.url === '/pushme') {
      res.end('success');
      return;
    }
    if (req.url === '/redirect') {
      res.writeHead(302, { location: '/never' }).end();
      return;
    }
    if (req.url === '/large') {
      res.end('a'.repeat(1048577));
      return;
    }
    const code =
      req.headers.host === 'wxpusher.zjiecode.com'
        ? 1000
        : ['www.pushplus.plus', 'www.weplusbot.com'].includes(
            req.headers.host,
          ) || ['/bark', '/opush'].includes(req.url)
        ? 200
        : 0;
    res.setHeader('content-type', 'application/json');
    res.end(
      JSON.stringify({
        id: 1,
        accepted: 2,
        failed: 0,
        code,
        StatusCode: 0,
        errcode: 0,
        ret: 0,
        retcode: 0,
        success: true,
        ok: true,
        content: { result: [1] },
        access_token: 'fixture-wework-access',
      }),
    );
  };
  async function start(server, port) {
    servers.push(server);
    server.listen(port, '127.0.0.1');
    await once(server, 'listening');
  }
  t.after(async () => {
    for (const server of servers) {
      server.closeAllConnections?.();
      await new Promise((resolve) => server.close(resolve));
    }
    assert.deepEqual(errors, []);
  });
  const local = http.createServer(handler);
  await start(local, 0);
  const origin = 'http://127.0.0.1:' + local.address().port;
  const secure = process.env.QL_NOTIFY_FIXTURE_TLS;
  if (secure) {
    // Never exercise fixed provider URLs on a machine with external routes.
    assert.deepEqual(fs.readdirSync('/sys/class/net'), ['lo']);
    for (const host of fixed) {
      const addresses = await dns.lookup(host, { all: true });
      assert.ok(
        addresses.length > 0 &&
          addresses.every((a) => a.address === '127.0.0.1'),
        host,
      );
    }
    const options = {
      key: fs.readFileSync(path.join(secure, 'server.key')),
      cert: fs.readFileSync(path.join(secure, 'server.crt')),
    };
    await start(https.createServer(options, handler), 443);
    await start(
      tls.createServer(options, (socket) => smtp(socket, received)),
      465,
    );
  }
  const cases = [
    {
      type: 'gotify',
      gotifyUrl: origin,
      gotifyToken: 'fixture-g',
      gotifyPriority: 5,
    },
    {
      type: 'goCqHttpBot',
      goCqHttpBotUrl: origin + '/cq',
      goCqHttpBotToken: 'fixture',
      goCqHttpBotQq: 'user_id=42',
    },
    { type: 'pushDeer', pushDeerUrl: origin + '/deer', pushDeerKey: 'fixture' },
    { type: 'chat', synologyChatUrl: origin + '/chat' },
    {
      type: 'bark',
      barkPush: origin + '/bark',
      barkIcon: 'icon',
      barkGroup: 'group',
      barkArchive: '1',
    },
    {
      type: 'telegramBot',
      telegramBotApiHost: origin,
      telegramBotToken: 'fixture',
      telegramBotUserId: 'test',
    },
    { type: 'weWorkBot', weWorkOrigin: origin, weWorkBotKey: 'fixture' },
    ...['0', '1', 'thumb'].map((id) => ({
      type: 'weWorkApp',
      weWorkOrigin: origin,
      weWorkAppKey: 'fixture,pass,user,agent,' + id,
    })),
    { type: 'pushMe', pushMeUrl: origin + '/pushme', pushMeKey: 'fixture' },
    { type: 'lark', larkKey: origin + '/lark', larkSecret: secret },
    {
      type: 'chronocat',
      chronocatURL: origin,
      chronocatToken: 'fixture',
      chronocatQQ: 'group_id=33&user_id=21',
    },
    {
      type: 'ntfy',
      ntfyUrl: origin,
      ntfyTopic: 'news',
      ntfyToken: 'fixture',
      ntfyActions: 'view, 打开, https://example.invalid',
    },
    {
      type: 'ntfy',
      ntfyUrl: origin,
      ntfyTopic: 'test',
      ntfyUsername: 'test',
      ntfyPassword: 'fixture',
    },
    {
      type: 'openiLink',
      openiLinkHubUrl: origin + '/',
      openiLinkAppToken: 'fixture',
      openiLinkContextToken: 'key',
    },
    {
      type: 'opush',
      opushKey: origin + '/opush',
      opushUrl: 'demo',
      opushLevel: 'high',
      opushGroup: 'jobs',
    },
    ...[
      'application/json',
      'text/plain',
      'application/x-www-form-urlencoded',
      'multipart/form-data',
    ].map((webhookContentType) => ({
      type: 'webhook',
      webhookUrl: origin + '/hooks?t=$title',
      webhookContentType,
      webhookMethod: 'PUT',
      webhookHeaders: 'X-Test: a\nx-test: b',
      webhookBody:
        webhookContentType === 'text/plain'
          ? '@literal\n$title\n$content'
          : 'title:$title\nmessage:$content\nid:42',
    })),
  ];
  if (secure)
    cases.push(
      ...['test', 'sctp42tkey', 'scx-11-test'].map((serverChanKey) => ({
        type: 'serverChan',
        serverChanKey,
      })),
      {
        type: 'dingtalkBot',
        dingtalkBotToken: 'fixture',
        dingtalkBotSecret: secret,
      },
      {
        type: 'aibotk',
        aibotkKey: 'test',
        aibotkType: 'room',
        aibotkName: 'test',
      },
      { type: 'iGot', iGotPushKey: 'FIXTURE' },
      { type: 'pushPlus', pushPlusToken: 'fixture' },
      { type: 'wePlusBot', wePlusBotToken: 'fixture' },
      {
        type: 'email',
        emailService: 'QQ',
        emailUser: 'fixture@example.invalid',
        emailPass: 'test',
        emailTo: 'one@example.invalid；two@example.invalid',
      },
      {
        type: 'wxPusherBot',
        wxPusherBotAppToken: 'test',
        wxPusherBotTopicIds: '1; 2;',
        wxPusherBotUids: 'A; B',
      },
      { type: 'wxPusherSpt', wxPusherSptList: ' A, B' },
      { type: 'wpush', wpushApiKey: 'fixture', wpushTopicCode: 'test' },
      {
        type: 'meowpush',
        meowpushKey: 'mp-fixture',
        meowpushGroup: ' jobs ',
        meowpushLevel: 'time-sensitive',
        meowpushUrl: 'myapp://jobs/1',
      },
    );
  return {
    cases,
    received,
    origin,
    secure,
    hold: () =>
      new Promise((resolve) => {
        hold = resolve;
      }),
  };
};
