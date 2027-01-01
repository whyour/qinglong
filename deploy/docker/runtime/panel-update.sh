#!/usr/bin/env bash

# This socket is local to the running panel and is never served over TCP.
ql_maintenance() {
  local result
  result=$(curl --fail --silent --show-error --noproxy '*' --max-time 65 \
    --unix-socket "${QL_RUST_BASE:-$dir_root}/.ql-maintenance/api.sock" \
    -X POST "http://localhost/$1") || return 1
  if ! jq -e '.code == 200' >/dev/null <<<"$result"; then
    printf '%s\n' "$result" >&2
    return 1
  fi
  jq -c '.data' <<<"$result"
}

reload_qinglong() {
  case "${1:-}" in
    system|data) ql_maintenance "$1" ;;
    '') ql_maintenance reload ;;
    *) return 1 ;;
  esac
}

update_qinglong() {
  local state job
  state=$(ql_maintenance update) || return 1
  job=$(jq -er '.id' <<<"$state") || return 1
  while [[ $(jq -r '.id' <<<"$state") == "$job" ]]; do
    case $(jq -r '.status' <<<"$state") in
      ready)
        [[ $needRestart == false ]] || reload_qinglong system
        return $? ;;
      failed|cancelled) printf '%s\n' "$state" >&2; return 1 ;;
      completed) return 0 ;;
    esac
    sleep 1
    state=$(ql_maintenance status) || return 1
  done
  return 1
}
