const assert = require('node:assert/strict');
const test = require('node:test');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { execFileSync, spawnSync } = require('node:child_process');

test('build verification accepts matching source and rejects stale or dirty artifacts', (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ql-build-source-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const git = (...args) =>
    execFileSync('git', args, { cwd: dir, stdio: 'pipe' });
  git('init');
  git('config', 'user.name', 'Build test');
  git('config', 'user.email', 'build-test@example.invalid');
  fs.writeFileSync(path.join(dir, 'pnpm-lock.yaml'), 'lockfileVersion: 6.0\n');
  fs.writeFileSync(path.join(dir, '.gitignore'), 'static/\n');
  git('add', '.');
  git('commit', '-m', 'fixture');
  fs.mkdirSync(path.join(dir, 'static/build'), { recursive: true });
  fs.mkdirSync(path.join(dir, 'static/dist'), { recursive: true });
  fs.writeFileSync(path.join(dir, 'static/build/app.js'), '');
  fs.writeFileSync(path.join(dir, 'static/dist/index.html'), '');
  const write = path.resolve('scripts/write-build-info.cjs');
  const verify = path.resolve('deploy/docker/verify-build.cjs');
  execFileSync(process.execPath, [write], { cwd: dir });
  execFileSync(process.execPath, [verify], { cwd: dir });
  const manifestPath = path.join(dir, 'static/build-info.json');
  const manifest = JSON.parse(fs.readFileSync(manifestPath));
  for (const invalid of [
    { ...manifest, sourceCommit: '0'.repeat(40) },
    { ...manifest, dirty: true },
    { ...manifest, lockfileSha256: '0'.repeat(64) },
  ]) {
    fs.writeFileSync(manifestPath, JSON.stringify(invalid));
    assert.notEqual(
      spawnSync(process.execPath, [verify], { cwd: dir }).status,
      0,
    );
  }
});

test('release images receive the same-run artifact and verify it before use', () => {
  const yaml = require('js-yaml');
  const workflow = yaml.load(
    fs.readFileSync('.github/workflows/build-docker-image.yml', 'utf8'),
  );
  assert.equal(
    workflow.jobs.build.uses,
    './.github/workflows/rust-candidate.yml',
  );
  const { jobs } = yaml.load(
    fs.readFileSync('.github/workflows/rust-candidate.yml', 'utf8'),
  );
  const upload = jobs.static.steps.find((s) =>
    s.uses?.startsWith('actions/upload-artifact@'),
  );
  const download = jobs.images.steps.find((s) =>
    s.uses?.startsWith('actions/download-artifact@'),
  );
  assert.equal(upload.with.name, download.with.name);
  assert.equal(upload.with['include-hidden-files'], true);
  assert.equal(jobs.images.needs, 'static');
  assert.equal(jobs.images.env.SOURCE_COMMIT, '${{ github.sha }}');
  const recipe = fs.readFileSync('deploy/docker/Dockerfile', 'utf8');
  assert.match(recipe, /RUN --network=none node verify-ui.cjs/);
  assert.doesNotMatch(recipe, /git clone|git fetch|pnpm build:back/);
});

test('web-only provenance rejects a dirty build and unlisted or stale files', (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ql-web-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  fs.mkdirSync(path.join(dir, 'static/dist'), { recursive: true });
  const hash = (s) =>
    require('node:crypto').createHash('sha256').update(s).digest('hex');
  const sourceCommit = '1'.repeat(40);
  fs.writeFileSync(path.join(dir, 'pnpm-lock.yaml'), 'deps');
  fs.writeFileSync(path.join(dir, 'static/dist/index.html'), 'hello');
  const manifest = {
    sourceCommit,
    version: 1,
    dirty: false,
    lockfileSha256: hash('deps'),
    files: { 'dist/index.html': hash('hello') },
  };
  const check = (patch) => {
    fs.writeFileSync(
      path.join(dir, 'static/build-info.json'),
      JSON.stringify({ ...manifest, ...patch }),
    );
    return spawnSync(
      process.execPath,
      [path.resolve('deploy/docker/verify-ui.cjs')],
      {
        cwd: dir,
        env: { ...process.env, SOURCE_COMMIT: sourceCommit },
      },
    ).status;
  };
  assert.equal(check({}), 0);
  for (const patch of [
    { dirty: true },
    { sourceCommit: '2'.repeat(40) },
    { lockfileSha256: hash('other') },
    { files: {} },
  ])
    assert.notEqual(check(patch), 0);
  fs.writeFileSync(path.join(dir, 'static/untracked'), '');
  assert.notEqual(check({}), 0);
});

test('complete artifact manifests reject changed, missing, extra files and untracked build inputs', (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ql-build-manifest-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const git = (...args) =>
    execFileSync('git', args, { cwd: dir, stdio: 'pipe' });
  git('init');
  git('config', 'user.name', 'Build test');
  git('config', 'user.email', 'build-test@example.invalid');
  fs.writeFileSync(path.join(dir, '.gitignore'), 'static/\n');
  fs.writeFileSync(path.join(dir, 'pnpm-lock.yaml'), 'lockfileVersion: 6.0\n');
  git('add', '.');
  git('commit', '-m', 'fixture');
  const artifacts = [
    'build/app.js',
    'build/services/http.js',
    'dist/index.html',
    'dist/chunks/main.js',
    'dist/assets/main.css',
    'dist/.well-known/config',
  ];
  for (const file of artifacts) {
    fs.mkdirSync(path.dirname(path.join(dir, 'static', file)), {
      recursive: true,
    });
    fs.writeFileSync(path.join(dir, 'static', file), file);
  }
  const write = path.resolve('scripts/write-build-info.cjs');
  const verify = path.resolve('deploy/docker/verify-build.cjs');
  const run = (script) =>
    spawnSync(process.execPath, [script], { cwd: dir, encoding: 'utf8' });
  assert.equal(run(write).status, 0);
  const manifestFile = path.join(dir, 'static/build-info.json');
  const original = fs.readFileSync(manifestFile, 'utf8');
  assert.deepEqual(
    Object.keys(JSON.parse(original).files).sort(),
    artifacts.sort(),
  );
  assert.equal(run(write).status, 0);
  assert.equal(fs.readFileSync(manifestFile, 'utf8'), original);
  assert.equal(run(verify).status, 0);
  for (const name of [
    'build/services/http.js',
    'dist/chunks/main.js',
    'dist/assets/main.css',
    'dist/.well-known/config',
  ]) {
    const file = path.join(dir, 'static', name);
    fs.writeFileSync(file, 'stale');
    assert.notEqual(run(verify).status, 0);
    fs.unlinkSync(file);
    assert.notEqual(run(verify).status, 0);
    fs.writeFileSync(file, name);
    assert.equal(run(verify).status, 0);
  }
  const extra = path.join(dir, 'static/build/stale.js');
  fs.writeFileSync(extra, 'extra');
  assert.notEqual(run(verify).status, 0);
  fs.unlinkSync(extra);
  const source = path.join(dir, 'custom.config.js');
  fs.writeFileSync(source, 'untracked build input');
  assert.equal(run(write).status, 0);
  assert.equal(JSON.parse(fs.readFileSync(manifestFile)).dirty, true);
  assert.notEqual(run(verify).status, 0);
  fs.unlinkSync(source);
  assert.equal(run(write).status, 0);
  assert.equal(run(verify).status, 0);
  fs.symlinkSync(path.join(dir, 'pnpm-lock.yaml'), extra);
  assert.notEqual(run(write).status, 0);
  assert.notEqual(run(verify).status, 0);
});
