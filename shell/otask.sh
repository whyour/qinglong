#!/usr/bin/env bash

random_delay() {
  local random_delay_max=$RandomDelay
  if [[ $random_delay_max ]] && [[ $random_delay_max -gt 0 ]]; then
    local file_param=$1
    local file_extensions=${RandomDelayFileExtensions-"js"}
    local ignored_minutes=${RandomDelayIgnoredMinutes-"0 30"}

    if [[ -n $file_extensions ]]; then
      if ! echo "$file_param" | grep -qE "\.${file_extensions// /$|\\.}$"; then
        # echo -e "\n当前文件需要准点运行, 放弃随机延迟\n"
        return
      fi
    fi

    local current_min
    current_min=$(date "+%-M")
    for minute in $ignored_minutes; do
      if [[ $current_min -eq $minute ]]; then
        # echo -e "\n当前时间需要准点运行, 放弃随机延迟\n"
        return
      fi
    done

    local delay_second=$(($(gen_random_num "$random_delay_max") + 1))
    local start_time
    if [[ $is_macos -eq 1 ]]; then
      start_time=$(date -v "+${delay_second}S" "+%Y-%m-%d %H:%M:%S")
    else
      start_time=$(date -d "+${delay_second} seconds" "+%Y-%m-%d %H:%M:%S")
    fi
    t '任务随机延迟 %s 秒，将于 %s 开始，配置文件参数 RandomDelay 置空可取消延迟\n' "$delay_second" "$start_time"
    sleep $delay_second
  fi
}

## scripts目录下所有可运行脚本数组
gen_array_scripts() {
  local dir_current=$(pwd)
  local i="-1"
  cd "$dir_scripts" || return $?
  for file in *; do
    if [[ -f $file ]] && [[ $file == *.js && $file != sendNotify.js ]]; then
      let i++
      array_scripts[i]=$file
      array_scripts_name[i]=$(grep -- "new Env" "$file" | awk -F '[(]' '{print $2}' | awk -F '[)]' '{print $1}' | sed 's:.*\('\''\|"\)\([^"'\'']*\)\('\''\|"\).*:\2:' | sed 's:"::g' | sed "s:'::g" | head -1)
      [[ -z ${array_scripts_name[i]} ]] && array_scripts_name[i]="$(t '<未识别出活动名称>')"
    fi
  done
  cd "$dir_current" || return $?
}

## 使用说明
usage() {
  gen_array_scripts
  t 'task命令运行本程序自动添加进crontab的脚本，需要输入脚本的绝对路径或去掉 “%s/” 目录后的相对路径（定时任务中请写作相对路径），用法为：' "$dir_scripts"
  t '1.%s <file_name>                                             # 依次执行，如果设置了随机延迟，将随机延迟一定秒数' "$cmd_task"
  t '2.%s <file_name> now                                         # 依次执行，无论是否设置了随机延迟，均立即运行，前台会输出日志，同时记录在日志文件中' "$cmd_task"
  t '3.%s <file_name> conc <环境变量名称> <账号编号，空格分隔>(可选的)  # 并发执行，无论是否设置了随机延迟，均立即运行，前台不产生日志，直接记录在日志文件中，且可指定账号执行' "$cmd_task"
  t '4.%s <file_name> desi <环境变量名称> <账号编号，空格分隔>         # 指定账号执行，无论是否设置了随机延迟，均立即运行' "$cmd_task"
  if [[ ${#array_scripts[*]} -gt 0 ]]; then
    t '\n当前有以下脚本可以运行:'
    for ((i = 0; i < ${#array_scripts[*]}; i++)); do
      echo -e "$(($i + 1)). ${array_scripts_name[i]}：${array_scripts[i]}"
    done
  else
    t '\n暂无脚本可以执行'
  fi
}

## run nohup，$1：文件名，不含路径，带后缀
run_nohup() {
  local file_name=$1
  nohup node "$file_name" &>"$log_path" &
}

env_str_to_array() {
  . "$file_env"
  local IFS="&"
  read -ra array <<<"${!env_param}"
  array_length=${#array[@]}
  clear_env
}

clear_non_sh_env() {
  # Only automatic Node/Python preloads reconstruct the generated environment.
  # Explicit interpreters and other commands must keep the shell-loaded values.
  if [[ $isJsOrPythonFile == 'true' ]]; then
    clear_env
  fi
}

append_node_dependency_path() {
  export PREV_NODE_PATH="${NODE_PATH:=}"

  # 用户依赖目录加入 NODE_PATH，替代 symlink 到 node_modules 的方式
  export NODE_PATH="${NODE_PATH:+${NODE_PATH}:}${dir_dep}"

  local pnpm_global_path
  if [[ -f "$dir_shell/node_path_cache.sh" ]]; then
    # Keep the cache helpers in the existing lookup subshell. Long-running
    # tasks only need the resulting path, not the parsed helper functions.
    pnpm_global_path=$(
      . "$dir_shell/node_path_cache.sh" && ql_get_node_global_path
    ) || true
  else
    pnpm_global_path=$(pnpm root -g 2>/dev/null) || true
  fi
  if [[ -n "$pnpm_global_path" ]]; then
    export QL_NODE_GLOBAL_PATH="$pnpm_global_path"
    export NODE_PATH="${NODE_PATH:+${NODE_PATH}:}${pnpm_global_path}"
  fi
}

enter_script_workdir() {
  local use_dot_prefix="$1"

  # 如果定时任务显式指定了工作目录，优先使用
  if [[ -n "${work_dir:=}" ]]; then
    local _target_dir
    if [[ "${work_dir}" == /* ]]; then
      _target_dir="${work_dir}"
    else
      _target_dir="${dir_scripts}/${work_dir}"
    fi
    if [[ -d "${_target_dir}" ]]; then
      cd "${_target_dir}" || return $?
      if [[ ${file_param} =~ "/" ]]; then
        local script_name="${file_param##*/}"
        if [[ "${use_dot_prefix}" == "true" ]]; then
          file_param="./${script_name}"
        else
          file_param="${script_name}"
        fi
      fi
      return
    fi
    t '警告：工作目录不存在 %s' "${_target_dir}"
  fi

  cd "$dir_scripts" || return $?
  if [[ ${file_param} =~ "/" ]]; then
    local script_dir="${file_param%/*}"
    local script_name="${file_param##*/}"

    if [[ -d ${script_dir} ]]; then
      cd "$script_dir" || return $?
      if [[ "${use_dot_prefix}" == "true" ]]; then
        file_param="./${script_name}"
      else
        file_param="${script_name}"
      fi
    fi
  fi
}

## 正常运行单个脚本，$1：传入参数
run_normal() {
  local file_param=$1
  if [[ $# -eq 1 ]] && [[ "$real_time" != "true" ]] && [[ "$no_delay" != "true" ]]; then
    random_delay "$file_param"
  fi

  enter_script_workdir || return $?

  if [[ $isJsOrPythonFile == 'false' ]]; then
    clear_non_sh_env
  fi
  run_task_command ${which_program:+"$which_program"} "$file_param" "${script_params[@]}"
}

safe_perl() {
  # Task environment values must not configure Perl before helper code runs.
  env -u PERL5OPT -u PERL5DB -u PERL5LIB -u PERLLIB -u PERL5SHELL -u PERL_LOCAL_LIB_ROOT perl "$@"
}

handle_env_split() {
  if [[ ! $num_param ]]; then
    num_param="1-max"
  fi

  env_str_to_array
  local tempArr=$(echo $num_param | sed "s/-max/-${array_length}/g" | sed "s/max-/${array_length}-/g" | safe_perl -pe "s|(\d+)(-\|~\|_)(\d+)|{\1..\3}|g")
  local runArr=($(eval echo $tempArr))
  array_run=($(awk -v RS=' ' '!a[$1]++' <<<"${runArr[*]}"))
}

## 并发执行时，设定的 RandomDelay 不会生效，即所有任务立即执行
run_concurrent() {
  local file_param="$1"
  local env_param="$2"
  local num_param=$(echo "$3" | safe_perl -pe "s|.*$2(.*)|\1|" | awk '{$1=$1};1')
  if [[ ! $env_param ]]; then
    t '\n缺少并发运行的环境变量参数'
    exit 1
  fi

  handle_env_split
  time=$(date "+$mtime_format")
  local single_log_time="$(format_log_time "$mtime_format" "$time")-$$"

  enter_script_workdir || return $?

  local j=0
  for i in "${array_run[@]}"; do
    single_log_path="$dir_log/$log_dir/${single_log_time}_$((j + 1)).log"
    let j++

    if [[ $isJsOrPythonFile == 'false' ]]; then
      export "${env_param}=${array[$i - 1]}"
      clear_non_sh_env
    fi
    # Without an explicit redirect Bash gives background jobs /dev/null.
    # Share the caller's input stream just like the CLI runner.
    envParam="${env_param}" numParam="${i}" run_task_command ${which_program:+"$which_program"} "$file_param" "${script_params[@]}" <&0 &>"$single_log_path" &
  done

  wait
  local k=0
  for i in "${array_run[@]}"; do
    single_log_path="$dir_log/$log_dir/${single_log_time}_$((k + 1)).log"
    let k++
    cat "$single_log_path"
    [[ -f $single_log_path ]] && rm -f "$single_log_path"
  done
}

run_designated() {
  local file_param="$1"
  local env_param="$2"
  local num_param=$(echo "$3" | safe_perl -pe "s|.*$2(.*)|\1|" | awk '{$1=$1};1')
  if [[ ! $env_param ]]; then
    t '\n缺少单独运行的参数 task xxx.js desi Test'
    exit 1
  fi

  handle_env_split

  if [[ $isJsOrPythonFile == 'false' ]]; then
    local n=0
    for i in "${array_run[@]}"; do
      array_str[n]=${array[$i - 1]}
      let n++
    done
    local envStr=$(
      IFS="&"
      echo "${array_str[*]}"
    )
    [[ ! -z $envStr ]] && export "${env_param}=${envStr}"
    clear_non_sh_env
  fi

  enter_script_workdir || return $?

  envParam="${env_param}" numParam="${num_param}" run_task_command ${which_program:+"$which_program"} "$file_param" "${script_params[@]}"
}

## 运行其他命令
run_else() {
  local file_param="$1"

  # 判断 file_param 本身是否是脚本文件
  local is_file_script="false"
  if [[ "$file_param" == *.js || "$file_param" == *.mjs ||
        "$file_param" == *.py || "$file_param" == *.pyc ||
        "$file_param" == *.sh || "$file_param" == *.ts ]]; then
    is_file_script="true"
  fi

  if [[ "$is_file_script" != "true" ]]; then
    # file_param 不是脚本，从后续参数中查找脚本路径来确定工作目录
    local script_for_dir=""
    for arg in "$@"; do
      if [[ "$arg" == *.js || "$arg" == *.mjs ||
            "$arg" == *.py || "$arg" == *.pyc ||
            "$arg" == *.sh || "$arg" == *.ts ]]; then
        script_for_dir="$arg"
        break
      fi
    done

    if [[ -n "$script_for_dir" ]]; then
      local saved_file_param="$file_param"
      file_param="$script_for_dir"
      enter_script_workdir true || return $?
      local adjusted_script="$file_param"
      file_param="$saved_file_param"

      shift
      if [[ $# == 1 ]]; then
        set -- "$adjusted_script"
      elif [[ $script_for_dir != "$adjusted_script" ]]; then
        local new_args=()
        for arg in "$@"; do
          if [[ "$arg" == "$script_for_dir" ]]; then
            new_args+=("$adjusted_script")
          else
            new_args+=("$arg")
          fi
        done
        set -- "${new_args[@]}"
        unset new_args
      fi
    else
      # 没有找到脚本参数，只 cd 到 scripts 目录
      enter_script_workdir true || return $?
      shift
    fi
  else
    # file_param 本身就是脚本，直接用 enter_script_workdir 处理
    enter_script_workdir true || return $?
    shift
  fi

  clear_non_sh_env
  run_task_command ${which_program:+"$which_program"} "$file_param" "$@"
}

check_file() {
  isJsOrPythonFile="false"
  if [[ $1 == *.js ]] || [[ $1 == *.mjs ]] || [[ $1 == *.py ]] || [[ $1 == *.pyc ]] || [[ $1 == *.ts ]]; then
    isJsOrPythonFile="true"
  fi
  if [[ -f $file_env ]]; then
    get_env_array
    if [[ $isJsOrPythonFile == 'true' ]]; then
      # Only the user interpreter should load sitecustomize and run hooks.
      append_node_dependency_path
      export PREV_NODE_OPTIONS="${NODE_OPTIONS:=}"
      export PREV_PYTHONPATH="${PYTHONPATH:=}"
      if [[ $1 == *.js ]] || [[ $1 == *.ts ]] || [[ $1 == *.mjs ]]; then
        local preload_path=${file_preload_js//\\/\\\\}
        preload_path=${preload_path//\"/\\\"}
        export NODE_OPTIONS="-r \"${preload_path}\" ${NODE_OPTIONS}"
      else
        export PYTHONPATH="${dir_preload}:${dir_config}:${PYTHONPATH}"
      fi
      return 0
    fi
    . "$file_env"
  fi
  # Shell exports may change PATH, PNPM_HOME or npm configuration.
  append_node_dependency_path
}

check_nounset() {
  # Bash already exposes the active options, including hook changes.
  if [[ $- == *u* ]]; then
    set_u_on="true"
    set +u
  fi
}

main() {
  if [[ $1 == *.js ]] || [[ $1 == *.mjs ]] || [[ $1 == *.py ]] || [[ $1 == *.pyc ]] || [[ $1 == *.sh ]] || [[ $1 == *.ts ]]; then
    case $# in
    1)
      run_normal "$1"
      ;;
    *)
      case $2 in
      now)
        run_normal "$1" "$2"
        ;;
      conc)
        run_concurrent "$1" "$3" "$*"
        ;;
      desi)
        run_designated "$1" "$3" "$*"
        ;;
      *)
        run_else "$@"
        ;;
      esac
      ;;
    esac
  elif [[ $# -eq 0 ]]; then
    echo
    usage
  else
    run_else "$@"
  fi
}

handle_task_start "${task_shell_params[@]}"
check_file "${task_shell_params[@]}"
if [[ $isJsOrPythonFile == 'false' ]]; then
  run_task_before "${task_shell_params[@]}"
fi
set_u_on="false"
check_nounset
main "${task_shell_params[@]}"
_task_exit_code=$?
if [[ "$set_u_on" == 'true' ]]; then
  set -u
fi
export NODE_PATH="${PREV_NODE_PATH}"
unset QL_NODE_GLOBAL_PATH
if [[ $isJsOrPythonFile == 'true' ]]; then
  export NODE_OPTIONS="${PREV_NODE_OPTIONS}"
  export PYTHONPATH="${PREV_PYTHONPATH}"
fi
run_task_after "${task_shell_params[@]}"
clear_env
handle_task_end "${task_shell_params[@]}"
return "$_task_exit_code"
