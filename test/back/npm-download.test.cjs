const test = require('node:test');
const assert = require('node:assert/strict');
const { createHash } = require('node:crypto');
const fs = require('node:fs/promises');
const os = require('node:os');
const path = require('node:path');
const { downloadArchive } = require('../../scripts/npm-panel/download.cjs');

const chunk = 512 * 1024;
const data = Buffer.alloc(4 * chunk + 97, 65);
data.fill(90, chunk);
const pin = {
  url: 'https://github.com/whyour/qinglong/releases/download/upgrade-rust-v3.0.0-rc.1/qinglong-test.tar.gz',
  size: data.length,
  sha256: createHash('sha256').update(data).digest('hex'),
};

async function fixture(t) {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-download-'));
  const env = { ...process.env };
  t.after(async () => {
    for (const key of ['PATH', 'npm_config_cache', 'QL_FIXTURE']) {
      if (env[key] === undefined) delete process.env[key];
      else process.env[key] = env[key];
    }
    await fs.rm(dir, { recursive: true, force: true });
  });
  process.env.PATH = dir + path.delimiter + env.PATH;
  process.env.npm_config_cache = path.join(dir, 'cache');
  await fs.writeFile(path.join(dir, 'archive'), data);
  // Stand in for curl, including its exit status and headers after redirects.
  await fs.writeFile(
    path.join(dir, 'curl'),
    `#!/usr/bin/env node
const fs=require('node:fs');
const args=process.argv.slice(2);
const get=flag=>args[args.indexOf(flag)+1];
const body=fs.readFileSync(__dirname+'/archive');
const scenario=process.env.QL_FIXTURE;
const range=args.includes('--range') ? get('--range') : '';
const [lo,hi]=range?range.split('-').map(Number):[0,body.length-1];
if(!get('--url').includes('api.github.com'))fs.appendFileSync(__dirname+'/requests',(range||'whole')+'\\n');
if(scenario.startsWith('api-')){
 const url=get('--url');
 if(url.includes('/tags/')){
    const asset={name:'qinglong-test.tar.gz',size:body.length,digest:'sha256:'+require('node:crypto').createHash('sha256').update(body).digest('hex'),id:1,browser_download_url:'${pin.url}',state:'uploaded'};
    if(scenario==='api-mismatch')asset.digest='sha256:bad';
    process.stdout.write(JSON.stringify({tag_name:'upgrade-rust-v3.0.0-rc.1',draft:false,assets:[asset]}));
    return;
 }
 if(url.includes('/assets/')){
    process.stdout.write('302 https://release-assets.githubusercontent.com/a?secret=private');
    return;
 }
 if(args.includes('--url')){process.stdout.write('000');process.exitCode=28;return;}
 if(!args.includes('--config') || args.join(' ').includes('secret') || !fs.readFileSync(0,'utf8').includes('?secret=private'))process.exit(2);
}else if(get('--url').includes('api.github.com'))process.exit(7);
let status=range?206:200;
let code=0;
let bytes=body.subarray(lo,hi+1);
let header='Content-Range: bytes '+range+'/'+body.length+'\\r\\n';
if(scenario==='fail' && lo===524288){status=503;code=22;bytes=Buffer.alloc(0);}
if(scenario==='fail' && lo===1048576) Atomics.wait(new Int32Array(new SharedArrayBuffer(4)),0,0,200);
if(scenario==='partial' && lo===0){code=56;bytes=bytes.subarray(0,65536);}
if(scenario==='ignore'){status=200;header='';code=range?63:0;bytes=range?Buffer.alloc(0):body;}
if(scenario==='duplicate')header+=header;
if(scenario==='wrong')header='Content-Range: bytes 1-10/11\\r\\n';
if(scenario==='missing')header='';
if(scenario==='short')bytes=bytes.subarray(0,50);
if(scenario==='rate'){status=429;code=22;header='Retry-After: 120\\r\\n';bytes=Buffer.alloc(0);}
fs.writeFileSync(get('--output'),bytes);
process.stdout.write('HTTP/1.1 302 Found\\r\\nLocation: https://example.invalid/?secret=do-not-log\\r\\nContent-Range: bytes '+range+'/'+body.length+'\\r\\n\\r\\nHTTP/1.1 '+status+' OK\\r\\n'+header+'\\r\\n'+status);
process.exitCode=code;
`,
    { mode: 0o700 },
  );
  let i = 0;
  return {
    dir,
    cache: path.join(process.env.npm_config_cache, '_qinglong-' + pin.sha256),
    requests: async () =>
      (await fs.readFile(path.join(dir, 'requests'), 'utf8'))
        .trim()
        .split('\n'),
    async install(scenario) {
      process.env.QL_FIXTURE = scenario;
      const file = path.join(dir, 'attempt-' + ++i);
      await downloadArchive(pin, file);
      assert.ok(data.equals(await fs.readFile(file)));
    },
  };
}

test('resume an interrupted 206 at its exact suffix', async (t) => {
  const f = await fixture(t);
  await f.install('partial');
  assert.deepEqual((await f.requests()).slice(0, 2), [
    '0-524287',
    '65536-524287',
  ]);
});

test('wait for siblings, reuse complete ranges, repair corrupt cache and evict on success', async (t) => {
  const f = await fixture(t);
  await assert.rejects(f.install('fail'), /503.*QL_NPM_ARCHIVE/);
  const prev = await f.requests();
  assert.equal(prev.filter((x) => x.startsWith('524288-')).length, 3);
  assert.deepEqual((await fs.readdir(f.cache)).sort(), ['0', '1048576']);
  await fs.writeFile(path.join(f.cache, '1048576'), Buffer.alloc(chunk + 32));
  await f.install('resume');
  const resumed = (await f.requests()).slice(prev.length);
  assert.equal(resumed[0], '524288-1048575');
  assert.ok(resumed.includes('1048576-1572863'));
  assert.ok(!resumed.includes('0-524287'));
  await assert.rejects(fs.stat(f.cache), { code: 'ENOENT' });
});

test('ignore Range only on a full 200 and restart without a range', async (t) => {
  const f = await fixture(t);
  await f.install('ignore');
  assert.deepEqual(await f.requests(), ['0-524287', 'whole']);
});

test('reject missing, duplicate, shifted and short ranges and avoid retrying a long 429', async (t) => {
  const f = await fixture(t);
  for (const scenario of ['missing', 'duplicate', 'wrong', 'short', 'rate']) {
    await assert.rejects(f.install(scenario), (error) => {
      assert.doesNotMatch(error.message, /do-not-log/);
      assert.match(
        error.message,
        scenario === 'rate' ? /429/ : /range response/,
      );
      return true;
    });
  }
  assert.equal((await f.requests()).length, 5);
});

test('a symlink in place of the cache must not receive any writes', async (t) => {
  const f = await fixture(t);
  await fs.mkdir(path.dirname(f.cache), { recursive: true });
  const elsewhere = path.join(f.dir, 'elsewhere');
  await fs.mkdir(elsewhere);
  await fs.symlink(elsewhere, f.cache);
  await f.install('resume');
  assert.deepEqual(await fs.readdir(elsewhere), []);
});

test('resolve the pinned asset after a connection failure and keep credentials off argv', async (t) => {
  const f = await fixture(t);
  await f.install('api-timeout');
  assert.deepEqual((await f.requests()).slice(0, 2), ['0-524287', '0-524287']);
  await assert.rejects(f.install('api-mismatch'), /does not match/);
});
