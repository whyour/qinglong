#!/usr/bin/env bash

# Cache discovery only, never the installed packages. Ordinary installs at the
# same root are visible immediately. TTL bounds changes outside known inputs.
# pnpm accepts mixed-case npm_config_* keys. Only exported variables
# can reach its process. Do not print values outside the cache-key pipe.
ql_node_config_names() {
  # Negated compgen filters retain matching names, including on Bash 3.
  compgen -e -X '![Nn][Pp][Mm]_[Cc][Oo][Nn][Ff][Ii][Gg]_*' || :
  compgen -e -X '![Pp][Nn][Pp][Mm]_*' || :
}

ql_node_path_cache_key() {
  local pnpm_bin node_bin name directory file
  pnpm_bin=$(type -P pnpm) || return 1
  node_bin=$(type -P node) || return 1
  {
    printf '%s\n' 'v2' "$EUID" "$PWD" "$PATH" "${HOME:-}" \
      "${PNPM_HOME:-}" "${XDG_CONFIG_HOME:-}" "${XDG_DATA_HOME:-}" \
      "$pnpm_bin" "$node_bin"
    printf '%s\n' "${QL_RUST_PANEL:-}" "${QL_CONTAINER:-}" "${QL_DIR:-}" "${NODE_OPTIONS:-}"
    while IFS= read -r name; do
      [[ $name != *[!a-zA-Z0-9_]* ]] || continue
      printf '%s=%s\n' "$name" "${!name}"
    done < <(ql_node_config_names)
    # Follow executable symlinks, detecting upgrades at the same command path.
    set -- "$pnpm_bin" "$node_bin"
    if [[ $pnpm_bin == /usr/local/bin/pnpm && -f /usr/local/lib/node_modules/pnpm/dist/pnpm.cjs ]]; then
      set -- "$@" /usr/local/lib/node_modules/pnpm/dist/pnpm.cjs
    fi
    stat -Lc '%n:%i:%s:%Y:%Z' "$@" 2>/dev/null || \
      stat -Lf '%N:%i:%z:%m:%c' "$@" 2>/dev/null
    directory=$PWD
    while :; do
      for file in "$directory/.npmrc" "$directory/pnpm-workspace.yaml"; do
        if [[ -f "$file" ]]; then
          printf '%s\n' "$file"
          cat -- "$file"
          printf '\n'
        fi
      done
      [[ "$directory" == / ]] && break
      directory=${directory%/*}
      [[ -n "$directory" ]] || directory=/
    done
    for file in /etc/npmrc /usr/local/etc/npmrc /usr/local/lib/node_modules/pnpm/npmrc \
      "${HOME:-}/.npmrc" \
      "${XDG_CONFIG_HOME:-${HOME:-}/.config}/pnpm/rc" \
      "${npm_config_userconfig:-${NPM_CONFIG_USERCONFIG:-/dev/null}}" \
      "${npm_config_globalconfig:-${NPM_CONFIG_GLOBALCONFIG:-/dev/null}}"; do
      if [[ -f "$file" ]]; then
        printf '%s\n' "$file"
        cat -- "$file"
        printf '\n'
      fi
    done
  } | cksum
}

ql_read_node_path_cache() {
  local cache="$1" key="$2" now
  local stored_key="" stored_at="" stored_path=""
  now=${EPOCHSECONDS:-$(date +%s)}
  if [[ -f "$cache" && ! -L "$cache" && -O "$cache" ]]; then
    if ! {
      IFS= read -r stored_key && IFS= read -r stored_at && IFS= read -r stored_path
    } < "$cache"; then
      return 1
    fi
    if [[ "$stored_key" == "$key" && "$stored_at" =~ ^(0|[1-9][0-9]{0,10})$ && "$stored_path" == /* ]] && \
      (( now >= stored_at && now - stored_at < 60 )); then
      printf '%s\n' "$stored_path"
      return 0
    fi
  fi
  return 1
}

# The release images install pnpm@10.34.11 with npm. Only that unmodified
# CLI and the stock container configuration have a known layout. Check the
# shipped files on refresh, never on a warm cache hit. A package upgrade,
# custom install or config must go through the real CLI.
ql_bundled_node_global_path() {
  [[ ${QL_RUST_PANEL:-} == 1 && ${QL_CONTAINER:-} == true && ${QL_DIR:-} == /ql && $PWD == /ql ]] || return 1
  [[ ${PNPM_HOME:-} == /ql/data/dep_cache/node && -z ${NODE_OPTIONS:-} && -z ${XDG_CONFIG_HOME:-} ]] || return 1
  [[ $(ql_node_config_names) == PNPM_HOME ]] || return 1
  [[ ${HOME:-} == /root || ${HOME:-} == /home/qinglong ]] || return 1
  local pkg=/usr/local/lib/node_modules/pnpm node_bin
  [[ $(command -v pnpm) == /usr/local/bin/pnpm && /usr/local/bin/pnpm -ef "$pkg/bin/pnpm.cjs" ]] || return 1
  node_bin=$(command -v node) || return 1
  # Alpine's non-amd64 images use the apk binary directly. Never accept a
  # PATH override, a broken local install or a user-supplied symlink.
  case "$node_bin" in
    /usr/local/bin/node) ;;
    /usr/bin/node)
      [[ -f /etc/alpine-release && ! -L /etc/alpine-release && ! -e /usr/local/bin/node && ! -L /usr/local/bin/node ]] || return 1
      ;;
    *) return 1 ;;
  esac
  [[ -f $node_bin && ! -L $node_bin && -x $node_bin ]] || return 1
  local file
  for file in /.npmrc /pnpm-workspace.yaml /ql/pnpm-workspace.yaml \
    "$HOME/.npmrc" "$HOME/.config/pnpm/rc" /etc/npmrc /usr/local/etc/npmrc "$pkg/npmrc"; do
    [[ ! -e $file && ! -L $file ]] || return 1
  done
  if [[ -e /ql/.npmrc || -L /ql/.npmrc ]]; then
    [[ -f /ql/.npmrc && ! -L /ql/.npmrc ]] || return 1
    printf '%s' strict-peer-dependencies=false | cmp -s - /ql/.npmrc || return 1
  fi
  # SHA-256 of the npm release entrypoint and the bundled implementation.
  sha256sum -c - >/dev/null 2>&1 <<CHECKSUMS || return 1
b276da51dc8ca5b0d3ee3371695b50fc8b3244b281b091c63a3f082a88dadeb9  $pkg/bin/pnpm.cjs
82725b26b506c05fd95d400e21e4078775a1fedb9782a350491c0e48767ee8bf  $pkg/dist/pnpm.cjs
CHECKSUMS
  printf '%s/global/5/node_modules\n' "$PNPM_HOME"
}

ql_discover_node_global_path() {
  local compile_cache="${dir_tmp}/pnpm-compile-${EUID}" mode
  # Cache compiled CLI code, never configuration or the discovered root. Keep
  # explicit Node settings and coverage runs untouched; older Node ignores this.
  if [[ -z "${NODE_COMPILE_CACHE+x}" && -z "${NODE_DISABLE_COMPILE_CACHE:-}" && -z "${NODE_V8_COVERAGE:-}" ]]; then
    if [[ ! -e "$compile_cache" && ! -L "$compile_cache" ]]; then
      (umask 077; mkdir -p -- "$dir_tmp" && mkdir -- "$compile_cache") 2>/dev/null || true
    fi
    if [[ -d "$compile_cache" && ! -L "$compile_cache" && -O "$compile_cache" ]]; then
      mode=$(stat -c '%a' "$compile_cache" 2>/dev/null) || \
        mode=$(stat -f '%Lp' "$compile_cache" 2>/dev/null) || mode=""
      if [[ "$mode" == 700 ]]; then
        NODE_COMPILE_CACHE="$compile_cache" pnpm root -g 2>/dev/null
        return $?
      fi
    fi
  fi
  pnpm root -g 2>/dev/null
}

# Keep the lock descriptor in a subshell so sourcing this helper never changes
# the caller's descriptors. A crashed refresher releases the kernel lock.
ql_refresh_node_global_path() (
  local cache="$1" key="$2" now result previous_umask
  # Keep one persistent lock per owner. Removing per-key lock files could
  # split concurrent waiters across different inodes during cache cleanup.
  local lock="${dir_tmp}/pnpm-root-${EUID}.lock"
  previous_umask=$(umask)
  umask 077
  if type -P flock &>/dev/null && mkdir -p -- "$dir_tmp" 2>/dev/null; then
    if [[ ! -L "$lock" && ( ! -e "$lock" || ( -f "$lock" && -O "$lock" ) ) ]] && \
      { exec 9>> "$lock"; } 2>/dev/null; then
      # BusyBox flock (Alpine) has no -w. Both implementations support -n;
      # bound contention retries and fall back immediately on other failures.
      # Never remove the lock file while waiters exist.
      local lock_attempt=0 lock_status
      while :; do
        if flock -n 9 2>/dev/null; then
          if ql_read_node_path_cache "$cache" "$key"; then
            return 0
          fi
          break
        else
          lock_status=$?
        fi
        [[ "$lock_status" == 1 && "$lock_attempt" -lt 20 ]] || break
        lock_attempt=$((lock_attempt + 1))
        sleep 0.1
      done
    fi
  fi

  # Private lock creation must not change pnpm's inherited creation mask.
  umask "$previous_umask"
  # Warm lookups never scan the directory. Retire old environment records on
  # refresh, while preserving the shared lock and unrelated cache files.
  find "$dir_tmp" -maxdepth 1 -type f -user "$EUID" \
    -name "pnpm-root-${EUID}-*.cache" -mmin +60 -delete 2>/dev/null || true
  now=${EPOCHSECONDS:-$(date +%s)}
  result=$(ql_bundled_node_global_path 9>&- || ql_discover_node_global_path 9>&-) || return $?
  # Never cache failed, empty, multiline or non-absolute answers.
  if [[ "$result" == /* && "$result" != *$'\n'* && "$result" != *$'\r'* ]]; then
    (
      umask 077
      mkdir -p -- "$dir_tmp" || exit 0
      local temporary
      temporary=$(mktemp "${cache}.XXXXXX") || exit 0
      if printf '%s\n%s\n%s\n' "$key" "$now" "$result" > "$temporary"; then
        mv -f -- "$temporary" "$cache" || rm -f -- "$temporary"
      else
        rm -f -- "$temporary"
      fi
    ) 2>/dev/null
  fi
  printf '%s\n' "$result"
)

ql_get_node_global_path() {
  # Without Node the cache key cannot be built. Avoid three subshells
  # while preserving the fallback for standalone pnpm executables.
  if [[ "${QL_NODE_PATH_CACHE:-1}" == 0 ]] || ! type -P node &>/dev/null; then
    pnpm root -g 2>/dev/null
    return $?
  fi

  local key cache
  key=$(ql_node_path_cache_key) || { pnpm root -g 2>/dev/null; return $?; }
  # Node and crond may have different working directories/configuration.
  # Preserve both discoveries instead of evicting each other on every run.
  cache="${dir_tmp}/pnpm-root-${EUID}-${key// /-}.cache"
  if ql_read_node_path_cache "$cache" "$key"; then
    return 0
  fi
  ql_refresh_node_global_path "$cache" "$key"
}
