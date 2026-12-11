const http = require('node:http');
const fs = require('node:fs');
const { createHash } = require('node:crypto');
const { gzipSync } = require('node:zlib');

const packages = Buffer.alloc(0);
const compressed = gzipSync(packages);
const arches = ['arm64', 'amd64'];
const indices = new Map(
  arches.flatMap((arch) => [
    ['main/binary-' + arch + '/Packages', packages],
    ['main/binary-' + arch + '/Packages.gz', compressed],
  ]),
);
const digest = (algo, buf) => createHash(algo).update(buf).digest('hex');
function release() {
  let contents =
    'Origin: Qinglong browser test\nSuite: stable\nCodename: bookworm\nDate: ' +
    new Date().toUTCString() +
    '\nArchitectures: ' +
    arches.join(' ') +
    '\nComponents: main\n';
  for (const [label, algorithm] of [
    ['MD5Sum', 'md5'],
    ['SHA256', 'sha256'],
  ]) {
    contents += label + ':\n';
    for (const [filename, body] of indices)
      contents +=
        ' ' +
        digest(algorithm, body) +
        ' ' +
        body.length +
        ' ' +
        filename +
        '\n';
  }
  return contents;
}
http
  .createServer((req, res) => {
    let bytes = 0;
    req.on('data', (chunk) => (bytes += chunk.length));
    req.on('end', () => {
      const u = new URL(req.url, 'http://localhost');
      fs.appendFileSync(
        '/tmp/settings-event-log',
        JSON.stringify({
          method: req.method,
          route: u.pathname,
          bytes,
          query: u.searchParams.has('title'),
        }) + '\n',
      );
      if (u.pathname === '/ready' || u.pathname === '/notify') {
        res.writeHead(200, { 'content-type': 'application/json' });
        return res.end('{"code":200,"ok":true}');
      }
      const root = '/dists/bookworm/';
      if (u.pathname.includes(root)) {
        const file = u.pathname.split(root)[1];
        if (file === 'Release') return res.end(release());
        if (indices.has(file)) return res.end(indices.get(file));
      }
      res.writeHead(404);
      res.end();
    });
  })
  .listen(17641, '127.0.0.1');
