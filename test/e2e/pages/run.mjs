import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { randomBytes, createHash } from 'node:crypto';
import { execFileSync, spawnSync } from 'node:child_process';

const here = path.dirname(fileURLToPath(import.meta.url));
const image = process.env.QL_UI_IMAGE;
if (!image)
  throw Error('Set QL_UI_IMAGE to the locally built QingLong image to verify');
if (process.env.BASE_URL || process.env.QL_UI_BASE)
  throw Error(
    'run.mjs starts its own isolated panel; use gate.mjs for a ready BASE_URL',
  );
const suffix = randomBytes(6).toString('hex'),
  container = 'ql-pages-' + suffix,
  network = container + '-net';
const output = path.resolve(
  process.env.QL_UI_OUTPUT || path.join(os.tmpdir(), container + '-results'),
);
const sections = process.argv.slice(2);
const verifyPackages = !sections.length || sections.includes('dependence');
const tmp = await fs.mkdtemp(path.join(os.tmpdir(), 'ql-pages-private-'));
const docker = (...args) =>
  execFileSync('docker', args, { encoding: 'utf8' }).trim();
const delay = (ms) => new Promise((r) => setTimeout(r, ms));
const sha = (buf) => createHash('sha256').update(buf).digest('hex');
const digest = async (url) => {
  const r = await fetch(url);
  if (!r.ok) throw Error('Unable to read ' + url);
  return sha(Buffer.from(await r.arrayBuffer()));
};
const proxy = container + '-proxy';
let created = false,
  networkCreated = false,
  proxyCreated = false;
try {
  await fs.mkdir(output, { recursive: true });
  const staticMount = [];
  if (process.env.QL_UI_DIST) {
    const dist = await fs.realpath(process.env.QL_UI_DIST);
    await fs.access(path.join(dist, 'index.html'));
    staticMount.push(
      '--mount',
      'type=bind,source=' + dist + ',target=/ql/static/dist,readonly',
    );
  }
  docker('network', 'create', '--internal', network);
  networkCreated = true;
  docker(
    'run',
    '-d',
    '--rm',
    '--name',
    container,
    '--network',
    network,
    '--cpus',
    process.env.QL_UI_CPUS || '1',
    '--memory',
    process.env.QL_UI_MEMORY || '512m',
    '--memory-swap',
    process.env.QL_UI_MEMORY || '512m',
    '-e',
    'TZ=Asia/Shanghai',
    ...staticMount,
    image,
  );
  created = true;
  // Docker Desktop does not publish ports directly on an internal network.
  // Relay only the panel HTTP port; the panel itself has no external route.
  const relay =
    "const net=require('node:net');net.createServer(s=>{const u=net.connect(5700,process.argv[1]);s.on('error',()=>u.destroy());u.on('error',()=>s.destroy());s.pipe(u).pipe(s)}).listen(5700,'0.0.0.0')";
  docker(
    'run',
    '-d',
    '--rm',
    '--name',
    proxy,
    '--entrypoint',
    'node',
    '-p',
    '127.0.0.1::5700',
    image,
    '-e',
    relay,
    container,
  );
  proxyCreated = true;
  docker('network', 'connect', network, proxy);
  const base = 'http://' + docker('port', proxy, '5700/tcp').split('\n')[0];
  let health;
  for (let i = 0; i < 120; i++) {
    try {
      const r = await fetch(base + '/api/health', {
        signal: AbortSignal.timeout(3000),
      });
      if (r.ok) {
        const data = await r.json();
        if (data.data?.status === 'ok') {
          health = data.data;
          break;
        }
      }
    } catch {}
    await delay(1000);
  }
  if (!health) throw Error('Panel health did not become ready');
  docker(
    'cp',
    path.join(here, 'fixture.py'),
    container + ':/tmp/ql-ui-fixture.py',
  );
  docker(
    'exec',
    container,
    'python3',
    '-m',
    'pip',
    'config',
    '--global',
    'set',
    'global.no-index',
    'true',
  );
  docker(
    'exec',
    container,
    'python3',
    '-m',
    'pip',
    'config',
    '--global',
    'set',
    'global.find-links',
    '/tmp/ql-ui-offline-wheelhouse',
  );
  docker(
    'exec',
    '-d',
    '-e',
    'QL_UI_FIXTURE_CONTAINER=1',
    container,
    'python3',
    '/tmp/ql-ui-fixture.py',
  );
  const html = await (await fetch(base + '/')).text();
  const entry = html.match(/(?:src=["'])([^"']*umi\.[a-z0-9]+\.js)["']/)?.[1];
  if (!entry) throw Error('Umi entry absent from index.html');
  const relative = entry.replace(/^\.\//, '').replace(/^\//, '');
  const backendPath = docker(
    'exec',
    container,
    'sh',
    '-ec',
    'if [ -x /ql/bin/qinglong-server ]; then echo /ql/bin/qinglong-server; else echo /ql/static/build/services/config.js; fi',
  ).trim();
  const manifest = {
    image,
    containerImageId: docker('inspect', '--format', '{{.Image}}', container),
    backendBuild: health.build,
    backendPath,
    backendSha256: docker('exec', container, 'sha256sum', backendPath).split(
      /\s+/,
    )[0],
    frontend: {
      indexSha256: sha(html),
      entry: relative,
      entrySha256: await digest(base + '/' + relative),
    },
    desktop: [1440, 900],
    mobile: [390, 844],
    cpus: process.env.QL_UI_CPUS || '1',
    memory: process.env.QL_UI_MEMORY || '512m',
    network:
      'isolated loopback fixtures; external network blocked by internal Docker network',
  };
  if (process.env.QL_UI_DIST) {
    const dist = process.env.QL_UI_DIST;
    if (
      manifest.frontend.indexSha256 !==
        sha(await fs.readFile(path.join(dist, 'index.html'))) ||
      manifest.frontend.entrySha256 !==
        sha(await fs.readFile(path.join(dist, relative)))
    )
      throw Error('served UI differs from QL_UI_DIST');
  }
  await fs.writeFile(
    path.join(output, 'manifest.json'),
    JSON.stringify(manifest, null, 2),
  );
  const c = spawnSync(
    process.execPath,
    [path.join(here, 'gate.mjs'), ...sections],
    {
      stdio: 'inherit',
      env: {
        ...process.env,
        BASE_URL: base,
        QL_UI_OUTPUT: output,
        QL_UI_STATE: path.join(tmp, 'storage.json'),
        QL_UI_PASSWORD_FILE: path.join(tmp, 'password'),
      },
    },
  );
  const status = c.status ?? 1;
  let probes;
  try {
    probes = {
      wheelImports: verifyPackages
        ? docker(
            'exec',
            container,
            'sh',
            '-c',
            'if [ -n "$PYTHON_VENV_DIR" ]; then p=/ql/$PYTHON_VENV_DIR/bin/python3; else p=python3; fi; "$p" -c "import ui_gate_fixture_desktop as d, ui_gate_fixture_mobile as m; print(d.VALUE, m.VALUE)"',
          )
        : 'not requested',
      memoryEvents: docker(
        'exec',
        container,
        'cat',
        '/sys/fs/cgroup/memory.events',
      ),
    };
  } catch {
    probes = { wheelImports: 'unavailable' };
  }
  await fs.writeFile(
    path.join(output, 'container-probes.json'),
    JSON.stringify(probes, null, 2),
  );
  console.log('Results: ' + output);
  process.exitCode =
    status ||
    Number(
      verifyPackages &&
        probes.wheelImports !== 'UI_FIXTURE_INSTALLED UI_FIXTURE_INSTALLED',
    );
} finally {
  if (proxyCreated) docker('stop', '-t', '2', proxy);
  if (created) docker('stop', '-t', '4', container);
  if (networkCreated) docker('network', 'rm', network);
  await fs.rm(tmp, { recursive: true, force: true });
}
