#!/usr/bin/env bash
# The previous image supplies the unmodified migration oracle. The target ELF
# is extracted from this CI run, never rebuilt or borrowed from the oracle.
set -euo pipefail
image=${1:?pass the verified legacy Node image ID}
rust=${2:?pass the candidate image ID}
[[ "$image" =~ ^sha256:[a-f0-9]{64}$ && "$rust" =~ ^sha256:[a-f0-9]{64}$ && "$image" != "$rust" ]]
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d)
cid=$(docker create --network none --pull=never "$rust")
trap 'docker rm -v "$cid" >/dev/null; rm -rf -- "$tmp"' EXIT
docker cp "$cid:/ql/bin/qinglong-server" "$tmp/"
test "$(docker image inspect -f '{{index .Config.Labels "ql.role"}}' "$rust")" = rust

# The release image has compiled modules under static/build. Expose the same
# relative imports as the source checkout without writing to the installation.
docker run --rm --network none --cpus=1 --memory=1g --memory-swap=1g --pull=never \
  --mount "type=bind,src=$tmp,dst=/accept/bin,readonly" \
  --mount "type=bind,src=$PWD/server/tests/contracts/migration-contract.cjs,dst=/accept/server/tests/contracts/migration-contract.cjs,readonly" \
  --mount "type=bind,src=$PWD/server/src/db/sql/panel_schema.sql,dst=/accept/server/src/db/sql/panel_schema.sql,readonly" \
  --mount "type=bind,src=$PWD/shell/api.sh,dst=/accept/shell/api.sh,readonly" \
  -e TZ=UTC -e QL_PANEL_BASELINE_ROOT=/tmp/reference -e QL_SHADOW_BIN=/accept/bin/qinglong-server -e NO_PROXY='*' -e no_proxy='*' \
  --entrypoint /bin/bash "$image" -ec '
    test ! -e /ql/bin/qinglong-server
    mkdir /tmp/reference
    ln -s /ql/node_modules /tmp/reference/node_modules
    ln -s /ql/static/build /tmp/reference/back
    test -s /tmp/reference/back/data/schemaMigrations.js
    node --test --test-reporter=tap /accept/server/tests/contracts/migration-contract.cjs
'
