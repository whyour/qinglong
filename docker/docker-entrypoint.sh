#!/bin/bash

dir_shell=/ql/shell
. $dir_shell/share.sh

export_ql_envs() {
  export BACK_PORT="${ql_port}"
  export GRPC_PORT="${ql_grpc_port}"
}

log_with_style() {
  local level="$1"
  local message="$2"
  local timestamp=$(date '+%Y-%m-%d %H:%M:%S')
  printf "\n[%s] [%7s]  %s\n" "${timestamp}" "${level}" "${message}"
}

# ============================================
# 确保当前用户对 /ql 和 /ql/data 目录有写入权限
# /ql/data 是 Docker Volume 挂载点，权限可能与 /ql 不同，需单独检测
# ============================================
ensure_ql_permissions() {
  local current_uid
  local current_gid
  current_uid=$(id -u)
  current_gid=$(id -g)

  if [ "$current_uid" -eq 0 ]; then
    return 0
  fi

  # ---- 检查 /ql 目录 ----
  if ! mkdir -p "$QL_DIR/.tmp" 2>/dev/null; then
    if chown -R "$current_uid:$current_gid" "$QL_DIR" 2>/dev/null; then
      log_with_style "INFO" "已修正 /ql 目录权限: UID=$current_uid GID=$current_gid"
    else
      local ql_owner
      ql_owner=$(stat -c '%u' "$QL_DIR" 2>/dev/null || stat -f '%u' "$QL_DIR" 2>/dev/null)
      log_with_style "ERROR" "============================================="
      log_with_style "ERROR" "  权限错误：无法写入 /ql 目录"
      log_with_style "ERROR" "  当前用户 UID: $current_uid"
      log_with_style "ERROR" "  /ql 目录所有者 UID: ${ql_owner:-未知}"
      log_with_style "ERROR" ""
      log_with_style "ERROR" "  解决方案："
      log_with_style "ERROR" "  1. 使用镜像内置用户: docker run --user ${ql_owner:-5432}:${ql_owner:-5432} ..."
      log_with_style "ERROR" "  2. 使用 root 运行: 移除 --user 参数"
      log_with_style "ERROR" "  3. 修正宿主机数据目录: chown -R $current_uid:$current_gid /path/to/ql/data"
      log_with_style "ERROR" "============================================="
      exit 1
    fi
  fi
  rmdir "$QL_DIR/.tmp" 2>/dev/null || true

  # ---- 检查 /ql/data 目录（Volume 挂载点，不在用户数据卷内创建临时文件） ----
  if [ ! -w "$QL_DIR/data" ] || [ ! -x "$QL_DIR/data" ]; then
    if chown "$current_uid:$current_gid" "$QL_DIR/data" 2>/dev/null; then
      log_with_style "INFO" "已修正 /ql/data 目录权限: UID=$current_uid GID=$current_gid"
      if [ ! -w "$QL_DIR/data" ] || [ ! -x "$QL_DIR/data" ]; then
        log_with_style "ERROR" "修正后仍无法写入 /ql/data，请检查挂载的数据卷权限"
        log_with_style "ERROR" "确保宿主机目录: chown -R $current_uid:$current_gid /your/data"
        exit 1
      fi
    else
      local data_owner
      data_owner=$(stat -c '%u' "$QL_DIR/data" 2>/dev/null || stat -f '%u' "$QL_DIR/data" 2>/dev/null)
      log_with_style "ERROR" "============================================="
      log_with_style "ERROR" "  权限错误：无法写入 /ql/data (Volume 挂载点)"
      log_with_style "ERROR" "  当前用户 UID: $current_uid"
      log_with_style "ERROR" "  /ql/data 所有者 UID: ${data_owner:-未知}"
      log_with_style "ERROR" ""
      log_with_style "ERROR" "  请修正宿主机数据目录权限："
      log_with_style "ERROR" "  chown -R $current_uid:$current_gid /your/ql/data"
      log_with_style "ERROR" "============================================="
      exit 1
    fi
  fi
}

# Fix DNS resolution issues in Alpine Linux
if [ -f /etc/alpine-release ]; then
  if ! grep -q "^options ndots:0" /etc/resolv.conf 2>/dev/null; then
    echo "options ndots:0" >> /etc/resolv.conf
    log_with_style "INFO" "🔧  0. 已配置 DNS 解析优化 (ndots:0)"
  fi
fi

# 确保 /etc/hosts 包含 localhost 解析（应对精简镜像或仅 IPv4/IPv6 环境）
if ! grep -qE '^127\.0\.0\.1[[:space:]]+.*localhost' /etc/hosts 2>/dev/null; then
  echo "127.0.0.1 localhost" >> /etc/hosts
  log_with_style "INFO" "🔧  0. 已添加 IPv4 localhost 解析"
fi
if ! grep -qE '^::1[[:space:]]+.*localhost' /etc/hosts 2>/dev/null; then
  echo "::1 localhost ip6-localhost ip6-loopback" >> /etc/hosts
  log_with_style "INFO" "🔧  0. 已添加 IPv6 localhost 解析"
fi

# 自定义用户（非 qinglong/root）可能 HOME 为空或不可写
# 修正 HOME 确保 npm/pip 等工具有可用的缓存目录
if [ ! -w "$HOME" ]; then
  mkdir -p "$QL_DIR/.tmp"
  export HOME="$QL_DIR/.tmp"
fi

# 在一切操作之前检查目录权限
ensure_ql_permissions

log_with_style "INFO" "🚀  1. 检测配置文件..."
load_ql_envs
export_ql_envs
# Capture the logical boot once. Native upgrades re-exec without changing it.
export QL_RUST_START_AT="$(date +%s)000"
export QL_RUST_BOOT_ID="${QL_RUST_BOOT_ID:-$(cat /proc/sys/kernel/random/boot_id)-$(awk '{print $22}' /proc/1/stat)}"
. "$dir_shell/env.sh"
import_config "$@"
fix_config
export_ql_envs
export QL_DATA_DIR="$dir_data" QlBaseUrl="$ql_base_url"
unset QL_RUST_ROLLBACK QL_RUST_PARENT_PID QL_RUST_CRON_HANDOFF QL_RUST_STARTUP QL_RUST_SCHEDULER QL_RUST_CRON_IDS
export QL_RUST_BIN="$QL_DIR/bin/qinglong-server" QL_RUST_PANEL=1
mkdir -p "$dir_config/.rust-scheduler" "$dir_db" || exit 1

# Match the original Alpine default. Only Rust admits tasks, crond sends hints.
unset QL_RUST_AUTO_CROND
if [[ -z ${QL_SCHEDULER:-} ]] && command -v crond >/dev/null; then
  export QL_SCHEDULER=system QL_RUST_AUTO_CROND=1
fi
if [[ ${QL_SCHEDULER:-} == system ]]; then
  export QL_RUST_CROND_DIR="${QL_RUST_CROND_DIR:-$(readlink -f /etc/crontabs)}"
  [[ -d $QL_RUST_CROND_DIR ]] && command -v crond >/dev/null || {
    echo "Missing BusyBox crond or spool" >&2
    exit 1
  }
fi

# Old scripts may call these by absolute path. Leave custom entries intact.
if [[ -n ${HOME:-} && ! -L $HOME/bin ]] && mkdir -p "$HOME/bin"; then
  if [[ -n ${QL_CLI_ROOT:-} ]]; then
    # Only an explicit local installation may replace the per-user commands.
    # Use the CLI's own entrypoint and crontab installers, as in the 2.x loader.
    [[ $QL_CLI_ROOT = /* ]] || { echo "QL_CLI_ROOT must be absolute" >&2; exit 1; }
    node - "$HOME/bin" "$QL_CLI_ROOT" "$dir_config/crontab.list" <<'JS' || exit 1
const [bin, root, table] = process.argv.slice(2);
const { installCliEntrypoints } = require(root + '/dist/local/entrypoints.js');
const { installCronEntrypoint } = require(root + '/dist/local/cronEntrypoint.js');
(async () => {
  await installCliEntrypoints(bin, root);
  await installCronEntrypoint(bin, root, table, process.env);
})().catch(() => {
  console.error('Failed to install QL_CLI_ROOT entrypoints');
  process.exitCode = 1;
});
JS
    export PATH="$HOME/bin:$PATH"
  else
    for command in ql task; do
      [[ -e $HOME/bin/$command || -L $HOME/bin/$command ]] || ln -s "/usr/local/bin/$command" "$HOME/bin/$command"
    done
  fi
fi

# Create the signing key once, without overwriting a concurrent first start.
# Keep it outside the config and script trees and out of diagnostic output.
if [[ -z ${JWT_SECRET:-} ]]; then
  key="$dir_data/.panel-jwt"
  if [[ ! -e "$key" && ! -L "$key" ]]; then
    (
      umask 077
      tmp=$(mktemp "$dir_data/.jwt.XXXXXXXX") || exit 1
      trap 'rm -f "$tmp"' EXIT
      openssl rand -hex 48 > "$tmp" || exit 1
      ln -T "$tmp" "$key" 2>/dev/null || [[ -f "$key" ]]
    ) || exit 1
  fi
  [[ ! -L "$key" && -f "$key" && $(stat -c '%a:%u:%s' "$key") == "600:$(id -u):97" ]] &&
    IFS= read -r JWT_SECRET < "$key" && [[ $JWT_SECRET =~ ^[a-f0-9]{96}$ ]] || {
      echo "Invalid stored signing key" >&2
      exit 1
    }
  export JWT_SECRET
fi

# Only the scheduler owner may launch hooks. A single marker survives exec
# into an active release, and is consumed before running either command.
unset QL_RUST_HOOK_TICKET QL_RUST_START_BOT QL_RUST_START_EXTRA
if [[ ! -v QL_RUST_LEGACY_DRAIN && ( $AutoStartBot == true || $EnableExtraShell == true ) ]]; then
  QL_RUST_HOOK_TICKET=$(mktemp -d /tmp/ql-start.XXXXXXXX) || exit 1
  export QL_RUST_HOOK_TICKET QL_RUST_START_BOT="$AutoStartBot" QL_RUST_START_EXTRA="$EnableExtraShell"
fi
exec "$QL_RUST_BIN" --http "$dir_db/database.sqlite" "$BACK_PORT"
