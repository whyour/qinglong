#!/usr/bin/env bash

delete_pm2() {
  cd "$dir_root" || return $?
  # Try to delete PM2 processes, but don't fail if PM2 is not available
  pm2 delete ecosystem.config.js 2>/dev/null || true
  # Also try to kill any directly spawned node processes
  pkill -f "node.*static/build/app.js" 2>/dev/null || true
}

load_node_runtime_args() {
  ql_node_runtime_args=()
  local runtime_args
  local helper="$dir_root/cli/src/internal/maintenance/nodeRuntime.cjs"
  if [[ -f "$helper" ]]; then
    runtime_args=$(node "$helper") || return $?
    if [[ -n "$runtime_args" ]]; then
      read -r -a ql_node_runtime_args <<<"$runtime_args"
    fi
  fi
}

reload_pm2() {
  cd "$dir_root" || return $?
  restore_env_vars

  # Try to start PM2, but handle failures gracefully
  if { [[ ${1:-} == --cold-rollback ]] || pm2 flush &>/dev/null; } &&
    pm2 startOrGracefulReload ecosystem.config.js --update-env; then
    return 0
  else
    local exit_code=$?
    t '警告: PM2 启动失败 (退出码: %s)，可能是由于硬件不兼容' "$exit_code"
    t '正在尝试直接使用 Node.js 启动服务...'
    load_node_runtime_args || return $?

    # Kill any existing node processes for qinglong
    pkill -f "node.*static/build/app.js" 2>/dev/null || true

    # Start node directly in the background. In containers, keep application
    # output on the container streams instead of duplicating Winston logs on disk.
    if [[ "$QL_CONTAINER" == "true" ]]; then
      nohup node "${ql_node_runtime_args[@]}" static/build/app.js >/proc/1/fd/1 2>/proc/1/fd/2 &
    else
      nohup node "${ql_node_runtime_args[@]}" static/build/app.js >"$dir_log/qinglong.log" 2>&1 &
    fi
    local node_pid=$!

    t '已使用 Node.js 直接启动服务 (PID: %s)' "$node_pid"
    t '注意: 使用此模式时，部分 PM2 管理功能将不可用'
    return 0
  fi
}
