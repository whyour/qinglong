// Bootstrap runs before the Rust binary exists. Match the range protocol in
// server/src/panel/upgrade/package/download/transfer/parts.rs. Only the URL
// pinned by pack.cjs may supply bytes, including across npm install attempts.
const assert = require('node:assert/strict');
const { execFile } = require('node:child_process');
const { randomUUID, createHash } = require('node:crypto');
const fs = require('node:fs/promises');
const path = require('node:path');
const { setTimeout: delay } = require('node:timers/promises');
const { promisify } = require('node:util');

const curl = promisify(execFile);
const chunk = 512 * 1024;
const interrupted = new Set([5, 6, 7, 16, 18, 28, 35, 52, 55, 56, 92]);
const mismatch = 'Invalid npm archive range response';
const recovery =
  'Retry npm install to resume or set QL_NPM_ARCHIVE to the matching local archive.';

// npm removes the package directory on failure. Store only complete segments
// outside it. Cache access is optional, e.g. on a read-only home directory.
async function cacheFor(digest) {
  const base = process.env.npm_config_cache;
  if (!base || !path.isAbsolute(base)) return;
  const dir = path.join(base, '_qinglong-' + digest);
  try {
    await fs.mkdir(dir, { mode: 0o700, recursive: true });
    const stat = await fs.lstat(dir);
    if (
      stat.isDirectory() &&
      stat.uid === process.getuid() &&
      !(stat.mode & 0o077)
    )
      return dir;
  } catch {}
}

async function cached(dir, start, length) {
  if (!dir) return;
  const name = path.join(dir, String(start));
  const file = await fs
    .open(
      name,
      fs.constants.O_RDONLY | fs.constants.O_NOFOLLOW | fs.constants.O_NONBLOCK,
    )
    .catch(() => null);
  if (!file) return;
  try {
    const stat = await file.stat();
    if (!stat.isFile() || stat.size !== length + 32) return;
    const bytes = Buffer.alloc(stat.size);
    const { bytesRead } = await file.read(bytes);
    const data = bytes.subarray(32);
    if (
      bytesRead === bytes.length &&
      createHash('sha256').update(data).digest().equals(bytes.subarray(0, 32))
    )
      return data;
  } finally {
    await file.close();
  }
}

async function save(dir, start, data) {
  if (!dir) return;
  const tmp = path.join(dir, randomUUID());
  // Another install can complete and evict this cache at any time.
  try {
    await fs.writeFile(
      tmp,
      Buffer.concat([createHash('sha256').update(data).digest(), data]),
      { flag: 'wx', mode: 0o600 },
    );
    await fs.rename(tmp, path.join(dir, String(start)));
  } catch {
    await fs.unlink(tmp).catch(() => {});
  }
}

// As in transfer/asset.rs, resolve the *pinned* GitHub asset at most once.
// Do not consult a rolling channel, persist a signed URL or put it in argv.
async function deliveryUrl(pin, until) {
  const match =
    /^https:\/\/github\.com\/whyour\/qinglong\/releases\/download\/(upgrade-rust-v[\w.+-]+)\/(qinglong-[\w.+-]+\.tar\.gz)$/.exec(
      pin.url,
    );
  if (!match) return;
  const [, tag, name] = match;
  const api = 'https://api.github.com/repos/whyour/qinglong/releases/';
  async function get(endpoint, accept, args) {
    const seconds = Math.min(
      30,
      Math.floor((until - performance.now()) / 1000),
    );
    if (seconds < 1) return;
    const reply = await curl(
      'curl',
      [
        '--disable',
        '--globoff',
        '--silent',
        '--fail',
        '--proto',
        '=https',
        '--connect-timeout',
        '10',
        '--max-time',
        String(seconds),
        '--user-agent',
        'qinglong-npm',
        '--header',
        'Accept: ' + accept,
        ...args,
        '--url',
        api + endpoint,
      ],
      { maxBuffer: 8 << 20 },
    ).catch(() => null);
    return reply?.stdout;
  }
  const json = await get('tags/' + tag, 'application/vnd.github+json', [
    '--max-filesize',
    '8388608',
  ]);
  if (!json) return;
  let release;
  try {
    release = JSON.parse(json);
  } catch {
    return;
  }
  const matches = Array.isArray(release?.assets)
    ? release.assets.filter((x) => x?.name === name)
    : [];
  const [asset] = matches;
  if (
    matches.length !== 1 ||
    release.draft !== false ||
    release.tag_name !== tag ||
    !Number.isSafeInteger(asset.id) ||
    asset.id < 1 ||
    asset.state !== 'uploaded' ||
    asset.browser_download_url !== pin.url ||
    asset.size !== pin.size ||
    asset.digest !== 'sha256:' + pin.sha256
  )
    throw new Error(
      'GitHub release asset does not match the pinned npm archive.',
    );
  const redirect = await get('assets/' + asset.id, 'application/octet-stream', [
    '--range',
    '0-0',
    '--max-filesize',
    '65536',
    '--output',
    '/dev/null',
    '--write-out',
    '%{http_code} %{redirect_url}',
  ]);
  if (
    !redirect?.startsWith('302 https://release-assets.githubusercontent.com/')
  )
    return;
  const url = redirect.slice(4);
  if (url.length <= 8192 && !/[^!-~]|["\\#]/.test(url)) return url;
}

async function request(pin, file, until, part, delivery) {
  const seconds = Math.min(
    part ? 120 : 600,
    Math.floor((until - performance.now()) / 1000),
  );
  if (seconds < 1) throw new Error('Download timed out. ' + recovery);
  const span = part && part.start + part.bytes + '-' + part.end;
  const limit = part ? part.end + 1 - part.start - part.bytes : pin.size;
  await fs.writeFile(file, Buffer.alloc(0), { mode: 0o600 });
  let code = 0,
    stdout;
  try {
    const pending = curl(
      'curl',
      [
        '--disable',
        '--globoff',
        '--http1.1',
        '--silent',
        '--fail',
        '--location',
        '--proto',
        '=https',
        '--proto-redir',
        '=https',
        '--connect-timeout',
        '15',
        '--max-time',
        String(seconds),
        '--speed-limit',
        '1024',
        '--speed-time',
        '90',
        '--max-filesize',
        String(limit),
        ...(part ? ['--range', span] : []),
        '--dump-header',
        '-',
        '--write-out',
        '%{http_code}',
        '--output',
        file,
        ...(delivery ? ['--config', '-'] : ['--url', pin.url]),
      ],
      { maxBuffer: 128 * 1024, timeout: seconds * 1000 + 1000 },
    );
    if (delivery) {
      pending.child.stdin.on('error', () => {});
      pending.child.stdin.end('url = "' + delivery + '"\n');
    }
    ({ stdout } = await pending);
  } catch (error) {
    code = error.killed ? 28 : error.code;
    stdout = error.stdout || '';
    if (code === 'ENOENT')
      throw new Error('curl is required to install Qinglong. ' + recovery);
  }
  // Never log response headers or redirect credentials. A redirect's range
  // must never authenticate bytes received from a different response.
  const status = Number(stdout.slice(-3));
  const headers = stdout
    .slice(0, -3)
    .split(/^HTTP\/\S+ /m)
    .at(-1);
  const ranges = [...headers.matchAll(/^content-range:[ \t]*([^\r\n]*)/gim)];
  if (part && status === 200 && !ranges.length && (code === 0 || code === 63))
    return 'whole';
  const received = (await fs.stat(file)).size;
  const retry =
    interrupted.has(code) ||
    (code === 22 && ([403, 404, 408, 429].includes(status) || status >= 500));
  if (code !== 0 && !retry)
    throw new Error(
      'Download failed (curl ' + code + ', HTTP ' + status + '). ' + recovery,
    );
  if (received || !retry) {
    assert.ok(
      part
        ? status === 206 &&
            ranges.length === 1 &&
            ranges[0][1].trim() === 'bytes ' + span + '/' + pin.size
        : status === 200 && !ranges.length,
      mismatch,
    );
    assert.ok(retry ? received < limit : received === limit, mismatch);
    if (part) {
      part.chunks.push(await fs.readFile(file));
      part.bytes += received;
    }
  }
  if (!retry) return 'done';
  const failure = new Error(
    'Download interrupted (curl ' +
      code +
      ', HTTP ' +
      status +
      '). ' +
      recovery,
  );
  if (part) {
    part.stalls = received >= 32768 ? 0 : part.stalls + 1;
    if (part.stalls >= 3) throw failure;
  }
  const wait = headers.match(/^retry-after:[ \t]*([^\r\n]+)/im);
  if (wait && (status === 429 || status === 503)) {
    const seconds = Number(wait[1]);
    if (!Number.isSafeInteger(seconds) || seconds < 0 || seconds > 30)
      throw failure;
    await delay(seconds * 1000);
  } else await delay(250);
  return !received && status !== 429 ? 'resolve' : 'retry';
}

async function downloadArchive(pin, archive) {
  assert.match(pin.sha256, /^[a-f0-9]{64}$/);
  assert.ok(
    Number.isSafeInteger(pin.size) &&
      pin.size > 0 &&
      pin.size <= 512 * 1024 * 1024,
  );
  const until =
    performance.now() +
    1000 * Math.max(600, Math.min(7200, Math.floor(pin.size / 8192)));
  const dir = await cacheFor(pin.sha256);
  const output = await fs.open(archive, 'wx', 0o600);
  let whole = false,
    resolved = false,
    delivery;
  try {
    const pending = [];
    for (let start = 0; start < pin.size; start += chunk) {
      const end = Math.min(start + chunk, pin.size) - 1;
      const data = await cached(dir, start, end - start + 1);
      if (data) await write(start, data);
      else pending.push({ start, end, bytes: 0, chunks: [], stalls: 0 });
    }
    async function write(start, data) {
      assert.equal(
        (await output.write(data, 0, data.length, start)).bytesWritten,
        data.length,
        'Incomplete npm archive write',
      );
    }
    async function transfer(part) {
      const file = archive + '-' + part.start;
      const result = await request(pin, file, until, part, delivery);
      if (result === 'done') {
        const data = Buffer.concat(part.chunks);
        await write(part.start, data);
        await save(dir, part.start, data);
      }
      await fs.unlink(file);
      return result;
    }
    let width = 1,
      clean = 0,
      previousRate = 0;
    while (pending.length) {
      const batch = pending.splice(0, width);
      const before = batch.reduce((sum, x) => sum + x.bytes, 0);
      const started = performance.now();
      const results = await Promise.allSettled(batch.map(transfer));
      const failure = results.find((x) => x.status === 'rejected');
      if (failure) throw failure.reason;
      if (results.some((x) => x.value === 'whole')) {
        whole = true;
        break;
      }
      if (!resolved && results.some((x) => x.value === 'resolve')) {
        resolved = true;
        delivery = await deliveryUrl(pin, until);
      }
      const retry = batch.filter((_, i) => results[i].value !== 'done');
      pending.unshift(...retry);
      const rate =
        ((batch.reduce((sum, x) => sum + x.bytes, 0) - before) * 1000) /
        Math.max(1, performance.now() - started);
      if (retry.length || (width > 1 && rate < previousRate / 2)) {
        width = 1;
        clean = 0;
      } else if (
        rate >= 32768 * width ||
        (width > 1 && rate > previousRate * 1.1) ||
        (width === 1 && ++clean >= 2)
      ) {
        width = Math.min(6, width + 1);
        clean = 0;
      }
      previousRate = rate;
    }
  } finally {
    await output.close();
  }
  if (whole) {
    for (let attempt = 1; attempt <= 3; attempt++) {
      if ((await request(pin, archive, until, undefined, delivery)) === 'done')
        break;
      if (attempt === 3)
        throw new Error('Whole archive download interrupted. ' + recovery);
    }
  }
  if (dir) await fs.rm(dir, { recursive: true, force: true }).catch(() => {});
}
module.exports = { downloadArchive };
