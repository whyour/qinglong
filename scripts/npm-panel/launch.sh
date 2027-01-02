#!/usr/bin/env bash
set -e
startup_error() {
  local message=$1
  case "${QL_LANG:-${LC_ALL:-${LC_MESSAGES:-${LANG:-zh}}}}" in
    en*|C|C.*|POSIX) message=$2 ;;
  esac
  printf '[%(%Y-%m-%d %H:%M:%S)T] [  ERROR]  %s\n' -1 "$message" >&2
  exit 1
}

entry=$1
shift
root=$(cd "$(dirname "$0")" && pwd -P)
export QL_DIR="$root/runtime" QL_CONTAINER=false QL_RUST_PANEL=1
export QL_RUST_BIN="$QL_DIR/static/build/qinglong-runtime-shadow"
if [[ ! -x $QL_RUST_BIN ]]; then
  startup_error \
    "缺少运行时。若 npm 12 拦截了安装脚本，请在安装目录核对版本后执行 npm install-scripts approve @whyour/qinglong && npm rebuild @whyour/qinglong。若下载失败，请检查网络或设置 QL_NPM_ARCHIVE 后重新安装。" \
    "Missing runtime. If npm 12 blocked installation, verify the version in the install directory and run npm install-scripts approve @whyour/qinglong && npm rebuild @whyour/qinglong. If the download failed, check connectivity or set QL_NPM_ARCHIVE and reinstall."
fi
if (( $(printf %s "$QL_DIR/.ql-maintenance/api.sock" | wc -c) >= 108 )); then
  startup_error "请缩短 npm 安装路径，以免超过 Linux 套接字路径限制" "Use a shorter npm prefix for the Linux socket paths."
fi

# A failing process substitution would otherwise silently select default paths.
ready=false
while IFS= read -r -d '' item; do
  if [[ $item == ready ]]; then ready=true; break; fi
  export "$item"
done < <(node "$root/environment.cjs" "$entry")
[[ $ready == true ]] || startup_error '加载 npm 配置失败，请检查数据目录和 .env' 'Failed to load npm settings. Check the data directory and .env'
unset item
# Use the candidate channel only when neither the host nor .env chose one.
if [[ -z $QL_BRANCH ]] && grep -Eq '^version: [0-9]+\.[0-9]+\.[0-9]+-rc\.[0-9]+$' "$QL_DIR/version.yaml"; then
  export QL_BRANCH=rc
fi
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
  [[ -x $PYTHON_VENV_DIR/bin/python3 ]] || { startup_error "Python 虚拟环境无效" "Invalid Python venv"; }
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
[[ $QL_SCHEDULER == node ]] || { startup_error "使用 npm 内置调度器前请停止外部 crond 计划" "Stop external crond schedules before using the npm timer."; }
case "${1:-}" in
  ''|reload) ;;
  drain) export QL_RUST_LEGACY_DRAIN=1 QL_RUST_NODE_TAKEOVER=offline ;;
  *) echo 'Usage: qinglong [drain]' >&2; exit 2 ;;
esac
unset QL_RUST_BASE QL_RUST_ORIGINAL QL_RUST_TRIAL QL_RUST_ROLLBACK QL_RUST_PARENT_PID
export QL_RUST_BOOT_ID="$(cat /proc/sys/kernel/random/uuid)" QL_RUST_START_AT="$(date +%s)000"
. "$QL_DIR/shell/share.sh"
. "$QL_DIR/shell/env.sh"
unset QL_RUST_TZ_REEXEC_MS
export QL_STARTUP_LANG="${QL_LANG:-}"
import_config "$@"
[[ -n $QL_STARTUP_LANG ]] || export QL_STARTUP_LANG="${QL_LANG:-}"
if [[ ${QL_RUST_LEGACY_DRAIN:-} != 1 ]]; then
  mkdir -p "$PIP_CACHE_DIR" "$dir_config/.rust-scheduler"
  fix_config
  if [[ $AutoStartBot == true ]]; then nohup ql bot >"$dir_log/bot.log" 2>&1 & fi
  if [[ $EnableExtraShell == true ]]; then nohup ql extra >"$dir_log/extra.log" 2>&1 & fi
fi
export QlBaseUrl="$ql_base_url"
exec "$QL_RUST_BIN" --http "$dir_db/database.sqlite" "$BACK_PORT"
