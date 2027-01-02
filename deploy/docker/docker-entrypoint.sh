#!/bin/bash

log_with_style() {
  local message=$2
  case "${QL_LANG:-${LC_ALL:-${LC_MESSAGES:-${LANG:-zh}}}}" in
    en*|C|C.*|POSIX) message=$3 ;;
  esac
  [[ $1 == INFO && (${LOG_LEVEL,,} == warn || ${LOG_LEVEL,,} == error) ]] && return 0
  printf '[%(%Y-%m-%d %H:%M:%S)T] [%7s]  %s\n' -1 "$1" "$message" >&2
}

# A mounted dotenv file is data, never a shell program. Explicit container
# settings win. Do not import loader, command or scheduler ownership switches.
if [[ -e /ql/.env || -L /ql/.env ]]; then
  [[ -f /ql/.env && ! -L /ql/.env ]] || { log_with_style ERROR '无效的 /ql/.env 文件' 'Invalid /ql/.env'; exit 1; }
  loaded=false
  while IFS= read -r -d '' setting; do
    if [[ $setting == DONE ]]; then loaded=true; break; fi
    export "$setting" || exit 1
  done < <(node - <<'JS'
const fs = require('node:fs');
const contents = fs.readFileSync('/ql/.env', 'utf8');
if (contents.includes('\0')) throw Error('Invalid /ql/.env');
const env = require('node:util').parseEnv(contents);
for (const key of [
  'DeployEnv', 'BIND_HOST', 'CORS_ORIGIN', 'QL_TRUST_PROXY', 'QL_LANG',
  'LOG_LEVEL', 'JWT_EXPIRES_IN', 'JWT_SECRET', 'TZ', 'QlBaseUrl',
  'QINIU_AK', 'QINIU_SK', 'QINIU_SCOPE',
]) {
  if (process.env[key] === undefined && Object.hasOwn(env, key)) {
    process.stdout.write(key + '=' + env[key] + '\0');
  }
}
process.stdout.write('DONE\0');
JS
  )
  [[ $loaded == true ]] || { log_with_style ERROR '加载 /ql/.env 失败' 'Failed to load /ql/.env'; exit 1; }
  unset setting loaded
fi

dir_shell=/ql/shell
. $dir_shell/share.sh

export_ql_envs() {
  export BACK_PORT="${ql_port}"
  export GRPC_PORT="${ql_grpc_port}"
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
      log_with_style "INFO" "已修正 /ql 目录权限: UID=$current_uid GID=$current_gid" "Fixed /ql permissions for $current_uid:$current_gid"
    else
      local ql_owner
      ql_owner=$(stat -c '%u' "$QL_DIR" 2>/dev/null || stat -f '%u' "$QL_DIR" 2>/dev/null)
      log_with_style ERROR "无法写入 /ql，当前用户 $current_uid:$current_gid，请检查权限或使用 --user ${ql_owner:-5432}:${ql_owner:-5432}" \
        "Cannot write /ql as $current_uid:$current_gid. Check permissions or use --user ${ql_owner:-5432}:${ql_owner:-5432}"
      exit 1
    fi
  fi
  rmdir "$QL_DIR/.tmp" 2>/dev/null || true

  # ---- 检查 /ql/data 目录（Volume 挂载点，不在用户数据卷内创建临时文件） ----
  if [ ! -w "$QL_DIR/data" ] || [ ! -x "$QL_DIR/data" ]; then
    if chown "$current_uid:$current_gid" "$QL_DIR/data" 2>/dev/null; then
      log_with_style "INFO" "已修正 /ql/data 目录权限: UID=$current_uid GID=$current_gid" "Fixed /ql/data permissions for $current_uid:$current_gid"
      if [ ! -w "$QL_DIR/data" ] || [ ! -x "$QL_DIR/data" ]; then
        log_with_style "ERROR" "修正后仍无法写入 /ql/data，请检查挂载的数据卷权限" "Cannot write /ql/data after repair. Check host volume permissions"
        log_with_style "ERROR" "确保宿主机目录: chown -R $current_uid:$current_gid /your/data" "Check host directory ownership for $current_uid:$current_gid"
        exit 1
      fi
    else
      local data_owner
      data_owner=$(stat -c '%u' "$QL_DIR/data" 2>/dev/null || stat -f '%u' "$QL_DIR/data" 2>/dev/null)
      log_with_style ERROR "无法写入 /ql/data，所有者 ${data_owner:-未知}，请检查用户 $current_uid:$current_gid 的挂载权限" \
        "Cannot write /ql/data owned by ${data_owner:-unknown}. Check volume permissions for $current_uid:$current_gid"
      exit 1
    fi
  fi
}

# Fix DNS resolution issues in Alpine Linux
if [ -f /etc/alpine-release ]; then
  if ! grep -q "^options ndots:0" /etc/resolv.conf 2>/dev/null; then
    echo "options ndots:0" >> /etc/resolv.conf
    log_with_style "INFO" "已配置 DNS 解析优化 (ndots:0)" "Configured DNS resolution (ndots:0)"
  fi
fi

# 确保 /etc/hosts 包含 localhost 解析（应对精简镜像或仅 IPv4/IPv6 环境）
if ! grep -qE '^127\.0\.0\.1[[:space:]]+.*localhost' /etc/hosts 2>/dev/null; then
  echo "127.0.0.1 localhost" >> /etc/hosts
  log_with_style "INFO" "已添加 IPv4 localhost 解析" "Added IPv4 localhost entry"
fi
if ! grep -qE '^::1[[:space:]]+.*localhost' /etc/hosts 2>/dev/null; then
  echo "::1 localhost ip6-localhost ip6-loopback" >> /etc/hosts
  log_with_style "INFO" "已添加 IPv6 localhost 解析" "Added IPv6 localhost entry"
fi

# 自定义用户（非 qinglong/root）可能 HOME 为空或不可写
# 修正 HOME 确保 npm/pip 等工具有可用的缓存目录
if [ ! -w "$HOME" ]; then
  mkdir -p "$QL_DIR/.tmp"
  export HOME="$QL_DIR/.tmp"
fi

# 在一切操作之前检查目录权限
ensure_ql_permissions

# import_config also reads the last saved UI language. An explicit launch
# setting wins for console messages without changing the script environment.
unset QL_RUST_TZ_REEXEC_MS
export QL_STARTUP_LANG="${QL_LANG:-}"
load_ql_envs
export_ql_envs
# Capture the logical boot once. Native upgrades re-exec without changing it.
export QL_RUST_START_AT="$(date +%s)000"
export QL_RUST_BOOT_ID="${QL_RUST_BOOT_ID:-$(cat /proc/sys/kernel/random/boot_id)-$(awk '{print $22}' /proc/1/stat)}"
. "$dir_shell/env.sh"
import_config "$@"
[[ -n $QL_STARTUP_LANG ]] || export QL_STARTUP_LANG="${QL_LANG:-}"
fix_config
export_ql_envs
export QL_DATA_DIR="$dir_data" QlBaseUrl="$ql_base_url"
unset QL_RUST_ROLLBACK QL_RUST_PARENT_PID QL_RUST_CRON_HANDOFF QL_RUST_STARTUP QL_RUST_SCHEDULER QL_RUST_CRON_IDS
export QL_RUST_BIN="$QL_DIR/bin/qinglong-server" QL_RUST_PANEL=1
mkdir -p "$dir_config/.rust-scheduler" "$dir_db" || exit 1

# Match the original Alpine default. Only Rust admits tasks, crond sends hints.
unset QL_RUST_AUTO_CROND
if [[ -z ${QL_SCHEDULER:-} ]]; then
  if command -v crond >/dev/null; then
    export QL_SCHEDULER=system QL_RUST_AUTO_CROND=1
  elif [[ -f /etc/debian_version && -z ${QL_RUST_CROND_DIR:-} ]]; then
    export QL_RUST_AUTO_CROND=0
  fi
fi
if [[ ${QL_SCHEDULER:-} == system ]]; then
  export QL_RUST_CROND_DIR="${QL_RUST_CROND_DIR:-$(readlink -f /etc/crontabs)}"
  [[ -d $QL_RUST_CROND_DIR ]] && command -v crond >/dev/null || {
    log_with_style ERROR "缺少 BusyBox crond 或计划目录" "Missing BusyBox crond or spool"
    exit 1
  }
fi

# Old scripts may call these by absolute path. Leave custom entries intact.
if [[ -n ${HOME:-} && ! -L $HOME/bin ]] && mkdir -p "$HOME/bin"; then
  if [[ -n ${QL_CLI_ROOT:-} ]]; then
    # Only an explicit local installation may replace the per-user commands.
    # Use the CLI's own entrypoint and crontab installers, as in the 2.x loader.
    [[ $QL_CLI_ROOT = /* ]] || { log_with_style ERROR "QL_CLI_ROOT 必须为绝对路径" "QL_CLI_ROOT must be absolute"; exit 1; }
    node - "$HOME/bin" "$QL_CLI_ROOT" "$dir_config/crontab.list" <<'JS' || exit 1
const [bin, root, table] = process.argv.slice(2);
const { installCliEntrypoints } = require(root + '/dist/local/entrypoints.js');
const { installCronEntrypoint } = require(root + '/dist/local/cronEntrypoint.js');
(async () => {
  await installCliEntrypoints(bin, root);
  await installCronEntrypoint(bin, root, table, process.env);
})().catch(() => {
  console.error(process.env.QL_STARTUP_LANG === 'zh' ? '安装 QL_CLI_ROOT 入口失败' : 'Failed to install QL_CLI_ROOT entrypoints');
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
      log_with_style ERROR "存储的签名密钥无效" "Invalid stored signing key"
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
