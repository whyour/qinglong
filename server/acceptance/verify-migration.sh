#!/usr/bin/env bash
# Exercise the shipped Node migrations and Rust binary on identical synthetic volumes.
set -euo pipefail
image=${1:?pass the verified rollback image ID}
[[ "$image" =~ ^sha256:[a-f0-9]{64}$ ]]
cd "$(dirname "$0")/../.."

# The release image has compiled modules under static/build. Expose the same
# relative imports as the source checkout without writing to the installation.
docker run --rm --network none --cpus=1 --memory=1g --memory-swap=1g --pull=never \
  --mount "type=bind,src=$PWD/server/tests/contracts/migration-contract.cjs,dst=/accept/server/tests/contracts/migration-contract.cjs,readonly" \
  --mount "type=bind,src=$PWD/server/src/db/sql/panel_schema.sql,dst=/accept/server/src/db/sql/panel_schema.sql,readonly" \
  --mount "type=bind,src=$PWD/shell/api.sh,dst=/accept/shell/api.sh,readonly" \
  -e TZ=UTC -e QL_PANEL_BASELINE_ROOT=/tmp/reference -e QL_SHADOW_BIN=/ql/bin/qinglong-server -e NO_PROXY='*' -e no_proxy='*' \
  --entrypoint /bin/bash "$image" -ec '
    test /ql/bin/qinglong-server -ef /ql/bin/qinglong-runtime-shadow
    mkdir /tmp/reference
    ln -s /ql/node_modules /tmp/reference/node_modules
    ln -s /ql/static/build /tmp/reference/back
    test -s /tmp/reference/back/data/schemaMigrations.js
    node --test --test-reporter=tap /accept/server/tests/contracts/migration-contract.cjs
'
