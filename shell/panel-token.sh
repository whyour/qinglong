#!/usr/bin/env bash

create_panel_token() {
  local token_file="${dir_root}/static/build/token.js"
  if [[ -f $token_file ]]; then
    __ql_token__=$(node "$token_file")
  else
    __ql_token__=$(ts-node-transpile-only "${dir_root}/back/token.ts")
  fi
}
