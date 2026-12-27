#!/usr/bin/env bash
set -e
entry=$1
shift
root=$(cd "$(dirname "$0")" && pwd -P)
export QL_DIR="$root/runtime" QL_CONTAINER=false QL_RUST_PANEL=1
export QL_RUST_BIN="$QL_DIR/static/build/qinglong-runtime-shadow"
if (( $(printf %s "$QL_DIR/.ql-maintenance/api.sock" | wc -c) >= 108 )); then
  echo "Use a shorter npm prefix for the Linux socket paths." >&2
  exit 1
fi
[[ -x $QL_RUST_BIN ]] || { echo 'Missing runtime. Install the npm archive with lifecycle scripts enabled.' >&2; exit 1; }

# A failing process substitution would otherwise silently select default paths.
ready=false
while IFS= read -r -d '' item; do
  if [[ $item == ready ]]; then ready=true; break; fi
  export "$item"
done < <(node "$root/environment.cjs" "$entry")
[[ $ready == true ]] || exit 1
unset item
export PNPM_HOME="${PNPM_HOME:-$QL_DATA_DIR/dep_cache/node}"
export PATH="$QL_DIR/bin:$PATH:$PNPM_HOME"
export NODE_PATH="$QL_DIR/node_modules:${NODE_PATH:-/usr/local/bin:/usr/local/lib/node_modules:$PNPM_HOME/global/5/node_modules}"
export BACK_PORT="${QlPort:-${BACK_PORT:-5700}}"
export QlPort="$BACK_PORT"
if [[ -n ${PYTHON_VENV_DIR:-} ]]; then
  [[ $PYTHON_VENV_DIR = /* ]] || PYTHON_VENV_DIR="$root/$PYTHON_VENV_DIR"
  if [[ $entry == qinglong && ! -x $PYTHON_VENV_DIR/bin/python3 ]]; then
    python3 -m venv "$PYTHON_VENV_DIR"
  fi
  [[ -x $PYTHON_VENV_DIR/bin/python3 ]] || { echo 'Invalid Python venv' >&2; exit 1; }
  unset PYTHON_HOME PYTHONUSERBASE PYTHONPATH
  export PATH="$PYTHON_VENV_DIR/bin:$PATH" PIP_CACHE_DIR="$PYTHON_VENV_DIR/pip"
else
  export PYTHON_HOME="${PYTHON_HOME:-$QL_DATA_DIR/dep_cache/python3}"
  export PYTHONUSERBASE="$PYTHON_HOME" PATH="$PATH:$PYTHON_HOME/bin" PIP_CACHE_DIR="$PYTHON_HOME/pip"
  py=$(python3 -c 'import sys; print("python%d.%d" % sys.version_info[:2])')
  export PYTHONPATH="$PYTHON_HOME:$PYTHON_HOME/lib/$py:$PYTHON_HOME/lib/$py/site-packages${PYTHONPATH:+:$PYTHONPATH}"
fi

case "$entry" in
  task) exec bash "$QL_DIR/shell/task.sh" "$@" ;;
  ql) exec bash "$QL_DIR/shell/update.sh" "$@" ;;
  qinglong) ;;
  *) exit 2 ;;
esac
cd "$QL_DIR"
export NODE_ENV=production
export QL_SCHEDULER="${QL_SCHEDULER:-node}"
[[ $QL_SCHEDULER == node ]] || { echo 'Stop external crond schedules before using the npm timer.' >&2; exit 1; }
case "${1:-}" in
  ''|reload) ;;
  drain) export QL_RUST_LEGACY_DRAIN=1 QL_RUST_NODE_TAKEOVER=offline ;;
  *) echo 'Usage: qinglong [drain]' >&2; exit 2 ;;
esac
unset QL_RUST_BASE QL_RUST_ORIGINAL QL_RUST_TRIAL QL_RUST_ROLLBACK QL_RUST_PARENT_PID
export QL_RUST_BOOT_ID="$(cat /proc/sys/kernel/random/uuid)" QL_RUST_START_AT="$(date +%s)000"
. "$QL_DIR/shell/share.sh"
. "$QL_DIR/shell/env.sh"
import_config "$@"
if [[ ${QL_RUST_LEGACY_DRAIN:-} != 1 ]]; then
  mkdir -p "$PIP_CACHE_DIR" "$dir_config/.rust-scheduler"
  fix_config
  if [[ $AutoStartBot == true ]]; then nohup ql bot >"$dir_log/bot.log" 2>&1 & fi
  if [[ $EnableExtraShell == true ]]; then nohup ql extra >"$dir_log/extra.log" 2>&1 & fi
fi
export QlBaseUrl="$ql_base_url"
exec "$QL_RUST_BIN" --http "$dir_db/database.sqlite" "$BACK_PORT"
