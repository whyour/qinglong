const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const { createHash } = require('node:crypto');
const { spawnSync } = require('node:child_process');

test('GitLab CI exclusively owns package writes and sends no token on redirects', (t) => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ql-gitlab-'));
  t.after(() => fs.rmSync(tmp, { force: true, recursive: true }));
  const lines = [];
  for (let i = 0; i < 11; i++) {
    const content = 'fixture-' + i;
    const digest = createHash('sha256').update(content).digest('hex');
    fs.writeFileSync(path.join(tmp, 'qinglong-' + i + '.tar.gz'), content);
    lines.push(
      [
        digest,
        content.length,
        'https://github.com/whyour/qinglong/releases/download/upgrade-rust-develop/qinglong-' +
          i +
          '.tar.gz',
      ].join('\t'),
    );
  }
  fs.writeFileSync(path.join(tmp, 'packages.tsv'), lines.join('\n') + '\n');
  fs.writeFileSync(
    path.join(tmp, 'curl'),
    `#!/bin/sh
set -eu
out=
header=
put=
redirect=
for arg; do
  case "$arg" in
    -L|*-sSL|*-fsSL) redirect=yes ;;
  esac
done
while [ "$#" -gt 1 ]; do
 case "$1" in
   --header) header=$2;shift ;;
   --upload-file) put=$2;shift ;;
   -o) out=$2;shift ;;
 esac
 shift
done
case "$1" in
  https://github.com/*)
    test -z "$header$put"
    cp "$(basename "$1")" "$out" ;;
  https://gitlab.com/api/v4/projects/39895802/packages/generic/qinglong-upgrades/*/bundle.tar.gz)
    file="digest-$(basename "$(dirname "$1")")"
    if test -n "$put";then
      test -z "$redirect" && test "$header" = "JOB-TOKEN: fixture" || exit 5
      test ! -f "$file"
      if test -n "\${DENY:-}";then printf 403;exit;fi
      cp "$put" "$file";printf 201
    else
      test -z "$header"
      if test -f "$file";then cp "$file" "$out";printf 200;else printf 404;fi
    fi ;;
  *) exit 6 ;;
esac
`,
    { mode: 0o700 },
  );
  const invoke = (env = {}) =>
    spawnSync('sh', [path.resolve('scripts/gitlab-upload.sh')], {
      cwd: tmp,
      env: {
        PATH: tmp + ':' + process.env.PATH,
        CI_PROJECT_ID: '39895802',
        CI_JOB_TOKEN: 'fixture',
        ...env,
      },
      encoding: 'utf8',
    });
  assert.notEqual(invoke({ CI_PROJECT_ID: '1' }).status, 0);
  assert.notEqual(invoke({ CI_JOB_TOKEN: '' }).status, 0);
  assert.notEqual(invoke({ DENY: 'yes' }).status, 0);
  assert.equal(
    fs.readdirSync(tmp).filter((x) => x.startsWith('digest-')).length,
    0,
  );
  const result = invoke();
  assert.equal(result.status, 0, result.stderr);
  assert.equal(
    fs.readdirSync(tmp).filter((x) => x.startsWith('digest-')).length,
    11,
  );
  assert.equal(invoke({ DENY: 'yes' }).status, 0);
  const existing = path.join(tmp, 'digest-' + lines[0].split('\t')[0]);
  fs.writeFileSync(existing, 'corrupted');
  assert.notEqual(invoke().status, 0);
  assert.equal(fs.readFileSync(existing, 'utf8'), 'corrupted');
});

test('channel publication waits for the exact runner commit and anonymous verification', () => {
  const workflow = require('js-yaml').load(
    fs.readFileSync('.github/workflows/build-docker-image.yml', 'utf8'),
  );
  const job = workflow.jobs['mirror-upgrades'];
  assert.equal(job.needs, 'publish-upgrade-bundles');
  assert.doesNotMatch(JSON.stringify(job), /GITLAB_TOKEN|CI_JOB_TOKEN/);
  const publish = fs.readFileSync('scripts/publish-upgrade-mirror.sh', 'utf8');
  assert.match(
    publish,
    /cmp .*mirror\/latest\.json[\s\S]+bash scripts\/stage-gitlab-upgrades\.sh[\s\S]+gh release download[\s\S]+git -C .* push/,
  );
  const ci = require('js-yaml').load(
    fs.readFileSync('scripts/gitlab-upgrades.yml', 'utf8'),
  );
  assert.match(ci.upload.rules[0].if, /39895802/);
  assert.deepEqual(ci.upload.script, ['sh upload.sh']);
  const stage = fs.readFileSync('scripts/stage-gitlab-upgrades.sh', 'utf8');
  assert.match(stage, /\.ref==\$ref and \.sha==\$sha/);
  assert.match(stage, /--force-with-lease="\$ref:\$commit"/);
  assert.doesNotMatch(stage, /CI_JOB_TOKEN|PRIVATE-TOKEN/);
});
