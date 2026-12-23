#!/usr/bin/env bash

reload_qinglong() {
  local reload_target="${1}"
  if [[ "$reload_target" == 'system' ]]; then
    QlPort="${ql_port:-${QlPort:-5700}}" QlBaseUrl="${ql_base_url:-${QlBaseUrl:-/}}" node "$dir_shell/upgrade.cjs" reload
    return $?
  fi

  # Data import and a plain service restart retain their existing behavior.
  echo -e "[reload_qinglong] deleting Triggered at $(date)" >>"${dir_log}/reload.log"
  sleep 3
  delete_pm2
  if [[ "$reload_target" == 'data' ]]; then
    rm -rf "${dir_data:?}"/*
    mv -f "$dir_tmp"/data/* "$dir_data"/ || return $?
  fi
  reload_pm2
}

## 更新 qinglong
update_qinglong() {
  local mirror="gitee"
  if curl --fail --silent --noproxy "*" --max-time 2 --head "https://github.com" >/dev/null; then
    mirror="github"
  fi
  t '使用 %s 源更新...\n' "$mirror"
  QlPort="${ql_port:-${QlPort:-5700}}" QlBaseUrl="${ql_base_url:-${QlBaseUrl:-/}}" node "$dir_shell/upgrade.cjs" update "$mirror" "$needRestart"
}
