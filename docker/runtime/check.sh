#!/usr/bin/env bash

copy_dep() {
  t '---> 1. 复制通知文件\n'
  t '---> 复制一份 %s 为 %s\n' "$file_notify_py_sample" "$file_notify_py"
  cp -fv $file_notify_py_sample $file_notify_py
  echo
  t '---> 复制一份 %s 为 %s\n' "$file_notify_js_sample" "$file_notify_js"
  cp -fv $file_notify_js_sample $file_notify_js
  t '---> 通知文件复制完成\n'
}

check_ql() {
  local basePath="${ql_base_url%/}"
  local api
  local attempt
  for ((attempt = 1; attempt <= 10; attempt++)); do
    api=$(curl -s --max-time 2 --noproxy "*" "http://localhost:${ql_port}${basePath}/")
    [[ $api =~ "<div id=\"root\"></div>" ]] && break
    sleep 1
  done
  t '\n=====> 检测面板'
  echo -e "\n\n$api\n"
  if [[ $api =~ "<div id=\"root\"></div>" ]]; then
    t '=====> 面板服务启动正常\n'
  else
    t '=====> 面板服务启动异常，请检查上方诊断信息\n'
    return 1
  fi
}

main() {
  fix_config
  copy_dep || return 1
  check_ql && ql_rust_command --healthcheck
}

main
