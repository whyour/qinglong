import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
const base = process.env.PANEL_URL;
const wanted = process.env.QL_UI_DIST;
const container = process.argv[2];
const sum = (bytes) => createHash('sha256').update(bytes).digest('hex');
const readExpected = (relative) =>
  wanted
    ? readFile(path.resolve(wanted, relative))
    : execFileSync(
        'docker',
        [
          'exec',
          container,
          'sh',
          '-ec',
          'if [ -f "$1" ]; then cat "$1"; else gzip -dc "$1.gz"; fi',
          'verify-ui',
          '/ql/static/dist/' + relative,
        ],
        { maxBuffer: 48 * 1024 * 1024 },
      );
const page = await fetch(base + '/');
assert(page.ok);
const html = Buffer.from(await page.arrayBuffer());
assert.equal(
  sum(html),
  sum(await readExpected('index.html')),
  'unexpected HTML',
);
const entry = html
  .toString()
  .match(/\bsrc=["']([^"']*\bumi(?:\.[\w-]+)?\.js)["']/);
assert(entry, 'Umi script element');
const target = new URL(entry[1], base);
assert.equal(target.origin, base);
const script = await fetch(target);
assert(script.ok);
const js = Buffer.from(await script.arrayBuffer());
assert.equal(
  sum(js),
  sum(await readExpected(path.basename(target.pathname))),
  'unexpected UI entry',
);
await writeFile(
  path.join(process.env.E2E_OUTPUT_DIR, 'ui-build.json'),
  JSON.stringify(
    {
      htmlSha256: sum(html),
      entry: path.basename(target.pathname),
      entrySha256: sum(js),
      expectedFrom: wanted ? 'QL_UI_DIST' : 'container image',
    },
    null,
    2,
  ),
);
