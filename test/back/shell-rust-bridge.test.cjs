const { test } = require('node:test');
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');

function run(t, commands) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ql rust '));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  fs.mkdirSync(path.join(root, 'static/build'), { recursive: true });
  fs.writeFileSync(path.join(root, 'static/build/token.js'), '');
  fs.writeFileSync(
    path.join(root, 'static/build/qinglong-runtime-shadow'),
    `#!/usr/bin/env bash
set -eu
case "$1" in
  --system-token)
    [[ $# == 2 && $2 == "$dir_db/database.sqlite" ]]
    echo request >> "$dir_root/calls"
    printf '%s\\n' "\${reply-fresh}"
    exit "\${failure:-0}" ;;
  --execution-uuid) echo 12345678-1234-4234-8234-123456789abc ;;
  *) exit 2 ;;
esac
`,
    { mode: 0o755 },
  );
  const result = spawnSync(
    'bash',
    [
      '-ec',
      `
    export dir_db="$dir_root/db"
    file_auth_token="$dir_root/token.json"
    source "$api"
    node() { echo node >> "$dir_root/legacy"; echo old; }
    ts-node-transpile-only() { node; }
    ${commands}
  `,
    ],
    {
      encoding: 'utf8',
      env: {
        PATH: process.env.PATH,
        dir_root: root,
        QL_RUST_PANEL: '1',
        api: path.resolve(__dirname, '../../shell/api.sh'),
      },
    },
  );
  assert.equal(result.status, 0, result.stderr);
  return fs.existsSync(path.join(root, 'legacy'));
}

test('standalone uses the packaged binary for missing cache and retries a 401 once', (t) => {
  assert.equal(
    run(
      t,
      `
    get_token
    [[ $__ql_token__ == fresh ]]
    echo '{"value":"stale","expiration":9999999999}' > "$file_auth_token"
    curl() { echo "$*" >> "$dir_root/http"; echo '{"code":401}'; }
    [[ $(ql_api_request http://localhost) == '{"code":401}' ]]
    [[ $(wc -l < "$dir_root/http") == 2 && $(wc -l < "$dir_root/calls") == 2 ]]
    head -1 "$dir_root/http" | grep -q 'Bearer stale'
    tail -1 "$dir_root/http" | grep -q 'Bearer fresh'
    # Simulate a system without procfs.
    source <(sed 's@/proc/sys/kernel/random/uuid@/dev/null/missing@g' "$api")
    ID=12
    init_execution_id
    [[ $ql_execution_id == client-12345678-1234-4234-8234-123456789abc ]]
  `,
    ),
    false,
  );
});

test('failed, empty or unsafe CLI output cannot reuse stale credentials or invoke Node', (t) => {
  assert.equal(
    run(
      t,
      `
    __ql_token__=stale
    if failure=3 create_token; then exit 1; else [[ $? == 3 && -z $__ql_token__ ]]; fi
    if reply= create_token; then exit 1; fi
    if reply=$'one\\ntwo' create_token; then exit 1; fi
    if QL_RUST_BIN=relative create_token; then exit 1; fi
    if QL_RUST_BIN="$dir_root/missing" create_token; then exit 1; fi
    [[ -z $__ql_token__ ]]
  `,
    ),
    false,
  );
});

test('rollback selects the original token helper', (t) => {
  assert.equal(
    run(
      t,
      `
    QL_RUST_ROLLBACK=1 create_token
    [[ $__ql_token__ == old && ! -e $dir_root/calls ]]
  `,
    ),
    true,
  );
});
