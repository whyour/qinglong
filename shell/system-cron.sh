# crond's supervisor survives the command to publish its actual exit code.
system_receipt_cli="$QL_DIR/static/build/bootstrap/systemCron.js"
if (( ${#BASH_SOURCE[@]} == 1 )); then
  # BusyBox remembers the PID of each foreground entry and suppresses its
  # next tick while it waits for a permit. Detach only that dispatch, never
  # a CLI invocation. The new Bash is still the receipt owner, and its child
  # still has to claim the global permit and pass the single-instance check.
  if [[ ${1:-} == --crond-worker ]]; then
    shift
  elif [[ ${QL_TRIGGER_SOURCE:-} == system && -n ${QL_SYSTEM_DISPATCHED:-} &&
          ${1:-} == --command-octal && -e /bin/busybox ]]; then
    dispatcher=$PPID
    # Depending on the login shell, crond's sh -c may not have exec'd Bash.
    if IFS= read -r parent < "/proc/$dispatcher/comm" && [[ $parent == sh || $parent == ash || $parent == bash ]]; then
      while read -r key value _; do
        if [[ $key == PPid: ]]; then dispatcher=$value; break; fi
      done < "/proc/$dispatcher/status"
    fi
    if [[ /proc/$dispatcher/exe -ef /bin/busybox ]] &&
       IFS= read -r parent < "/proc/$dispatcher/comm" && [[ $parent == crond ]]; then
      /bin/bash "${BASH_SOURCE[0]}" --crond-worker "$@" </dev/null &
      exit $?
    fi
  fi
  if [[ ${1:-} == --command-octal || ${1:-} == --command-escaped ]]; then
    (( $# >= 2 )) || exit 2
    printf -v system_cron_command '%b' "$2"
    set -- "$system_cron_command" "${@:3}"
  fi
  entered=${EPOCHREALTIME:-}
  entered=${entered/./}
  if [[ ! $entered =~ ^[0-9]{13,}$ ]]; then entered="$(date +%s)000"; fi
  export QL_SYSTEM_ENTERED="${entered:0:13}"
  if ! IFS= read -r uuid 2>/dev/null < /proc/sys/kernel/random/uuid; then
    uuid=$(node -p 'require("crypto").randomUUID()') || exit 1
  fi
  export QL_TRIGGER_ID="system-$ID-$uuid"
  # Keep the claim acknowledgement separate from both task output and the
  # exit code: 75 can also be the actual exit code of a launched command.
  {
    claimed=$(exec /bin/bash -c '
      node "$1" start "$ID" "$PPID" "$QL_TRIGGER_ID" "$$" || {
        status=$?; [ "$status" = 75 ] && exit 0; exit "$status"
      }
      echo claimed >&3
      exec 3>&-
      command=$2
      shift 2
      eval "$command"
    ' bash "$system_receipt_cli" "$@" 3>&1 >&4 4>&-)
    status=$?
  } 4>&1
  [[ $claimed == claimed ]] || exit "$status"
  # Capture the command end before launching Node or waiting for a SQLite writer.
  ended=${EPOCHREALTIME:-}
  ended=${ended/./}
  if [[ ! $ended =~ ^[0-9]{13,}$ ]]; then ended="$(date +%s)000"; fi
  while :; do
    node "$system_receipt_cli" finish "$ID" "$$" "$QL_TRIGGER_ID" "$status" "${ended:0:13}" && break
    [[ $? == 75 ]] || break
    sleep 2
  done
  exit "$status"
fi

# Old crontabs enter via task.sh or update.sh. Replay their exact arguments
# through the same supervisor; the exported trigger ID prevents recursion.
exec /bin/bash "${BASH_SOURCE[0]}" 'exec /bin/bash "$@"' "${BASH_SOURCE[1]}" "$@"
