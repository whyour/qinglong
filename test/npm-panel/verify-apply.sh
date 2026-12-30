#!/usr/bin/env bash
set -euo pipefail
[[ $1 == sha256:* && -f $2 && -f $3 ]]
for lang in en zh; do
  docker run --rm -e QL_LANG="$lang" --network none --cpus=1 --memory=1g --memory-swap=1g --pull=never \
    -v "$2:/bundle.tgz:ro" -v "$3:/candidate.tgz:ro" \
    -v "$PWD/test/npm-panel/verify-apply.py:/check.py:ro" --entrypoint sh "$1" -ec '
      export QL_NPM_ARCHIVE=/bundle.tgz
      mkdir /tmp/i && cd /tmp/i
      npm install --no-audit --no-fund --offline /candidate.tgz
      cd /tmp/i/node_modules/@whyour/qinglong
      test ! -L runtime/.env
      cp .env.example .env
      ln -s ../.env runtime/.env
      node install.cjs
      test ! -L runtime/.env
      cmp .env.example .env
      if [ "$QL_LANG" = en ]; then
        set -- QL_DATA_DIR=/tmp/data
        data=/tmp/data
      else
        set --
        data=/tmp/ql/data
      fi
      cd /tmp/i
      env -i "$@" QL_LANG="$QL_LANG" QL_UPGRADE_FILE=/bundle.tgz QL_BRANCH=develop \
        PATH="$PATH" HOME=/tmp SHELL=/bin/bash ./node_modules/.bin/qinglong >/tmp/runlog 2>&1 &
      cd node_modules/@whyour/qinglong
      python3 -I /check.py
      test -s "$data/db/database.sqlite"
      test -s "$data/.panel-jwt"
      if [ "$QL_LANG" = en ]; then test ! -e /tmp/ql/data; fi
    '
done
