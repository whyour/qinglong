#!/bin/bash
# Isolated Alpine test container only. Keep the real supervisor and crond.
# The stub holds the first permit request across a minute and denies the
# second. No second task body may run. There is no spool rewrite between ticks.
set -euo pipefail
[[ -f /.dockerenv && ${QL_ACCEPTANCE:-} == ql-small-* && -x /bin/busybox ]]
export QL_DIR=/ql
scratch=$(mktemp -d)
export TRACE=$scratch/trace
mkdir "$scratch/bin" "$scratch/spool"
export PATH="$scratch/bin:$PATH"
cat > "$scratch/bin/node" <<'SH'
#!/bin/sh
set -eu
test "$1" = "$QL_DIR/static/build/bootstrap/systemCron.js"
test "$3" = 7
case "$2" in
  start)
    echo "request $5 $QL_SYSTEM_DISPATCHED" >> "$TRACE"
    if ! mkdir "$TRACE.claimed" 2>/dev/null; then exit 75; fi
    sleep 73
    ;;
  finish)
    echo "receipt $5 $6" >> "$TRACE"
    ;;
  *) exit 1 ;;
esac
SH
chmod 700 "$scratch/bin/node"
cat > "$scratch/spool/root" <<'RULE'
* * * * * QL_SYSTEM_DISPATCHED=$(date +\%s) QL_SYSTEM_RULE='* * * * *' ID=7 QL_TRIGGER_SOURCE=system bash "$QL_DIR/shell/system-cron.sh" --command-octal 'echo executed >> "$TRACE"; exit 17'
RULE
chmod 600 "$scratch/spool/root"
crond -f -d 0 -c "$scratch/spool" 2>"$scratch/log" &
daemon=$!
trap 'kill "$daemon" 2>/dev/null || true; wait "$daemon" || true; rm -rf -- "$scratch"' EXIT
for ((i=0; i<150; i++)); do
  if [[ -s $TRACE ]] && grep -q '^receipt ' "$TRACE"; then break; fi
  sleep 1
done
cat "$TRACE"
grep 'already running' "$scratch/log" || true
awk '
  $1=="request" {
    if (++seen==1) { first=$2; at=$3 }
    if (seen==2 && first!=$2 && int($3/60)==int(at/60)+1) adjacent=1
  }
  $1=="executed" { bodies++ }
  $1=="receipt" && $2==first && $3==17 { receipts++ }
  END {exit !(seen==2 && adjacent && bodies==1 && receipts==1)}
' "$TRACE"
