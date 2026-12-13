#!/usr/bin/env bash
# Run on env-access dev only. Pass a fresh staging directory as cwd.
set -euo pipefail
: "${QL_DEV_FIXTURE:?isolated dev staging directory required}"
[[ "$PWD" == "$QL_DEV_FIXTURE" && "$PWD" == /tmp/ql-startup.* ]]
mem=$1
tag=$2
[[ "$mem" == 512 || "$mem" == 1024 ]]
[[ "$tag" =~ ^[a-z0-9]+$ ]]
name="ql-startup-$tag-${PWD##*.}"
name=$(printf '%s' "$name" | tr '[:upper:]' '[:lower:]')
volume=$(mktemp -d "$PWD/$tag.XXXXXXXX")
mkdir -p "$volume"/{db,spool,config,bin}
echo test-only > "$volume/fixture"
: > "$volume/config/config.sh"
cat >"$volume/bin/crond" <<'EOF'
#!/bin/sh
exec /work/musl/ld /work/musl/busybox crond "$@"
EOF
cat >"$volume/bin/crontab" <<'EOF'
#!/bin/sh
exec /work/musl/ld /work/musl/busybox crontab -c /ql/data/spool "$@"
EOF
cat >"$volume/bin/task" <<'EOF'
#!/bin/sh
printf '%s %s\n' "$ID" "$QL_TRIGGER_ID" >>/ql/data/events
if [ "$ID" = 200 ] && [ -f /ql/data/hold ]; then
  echo "$QL_TRIGGER_ID" >/ql/data/inflight
  while [ -f /ql/data/hold ]; do sleep 0.05; done
  echo "$QL_TRIGGER_ID" >/ql/data/completed
fi
EOF
chmod 700 "$volume"/bin/*
image=whyour/qinglong:debian-dev
cid=
cleanup(){
  if [[ -n "$cid" ]]; then
    docker logs --tail 25 "$cid" > "$tag-console.log" 2>&1 || true
    docker rm -f "$cid" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT
common=(--network none --cpus 1 --memory "${mem}m" --memory-swap "${mem}m" --no-healthcheck --name "$name" --entrypoint bash -v "$PWD:/work:ro" -v "$PWD/extra/node_modules:/ql/static/node_modules:ro" -v "$volume:/ql/data" -e QL_STARTUP_FIXTURE=isolated -e QL_DIR=/ql -e QL_DATA_DIR=/ql/data -e NODE_ENV=production -e QL_CONTAINER=true -e QL_SCHEDULER=system -e TZ=UTC -e BIND_HOST_GRPC=127.0.0.1)
docker run --rm "${common[@]}" -w /work/base -e NODE_PATH=/work/tools/node_modules:/work/extra/node_modules:/ql/node_modules -e TS_NODE_PROJECT=/work/base/back/tsconfig.json "$image" -ec 'export PATH=/ql/data/bin:$PATH; node -r ts-node/register/transpile-only /work/runtime-shadow/startup-contract.cjs seed'
start(){
 cid=$(docker run -d "${common[@]}" -e QL_RUST_STARTUP=1 -e QL_RUST_BIN=/work/build/release/qinglong-runtime-shadow -e QL_RUST_CROND_DIR=/ql/data/spool -v "$PWD/compiled:/ql/static/build:ro" "$image" -ec 'export PATH=/ql/data/bin:$PATH; exec bash /work/docker/docker-entrypoint.sh')
}
probe(){
 docker exec "$cid" node /work/runtime-shadow/startup-contract.cjs "$1"
}
start
probe dual
docker exec -d "$cid" sh -c 'node /work/runtime-shadow/startup-contract.cjs outage >/ql/data/outage.log 2>&1'
for ((i=0;i<45;i++));do
 [[ -s "$volume/unclean" ]] && break
 sleep 1
done
cat "$volume/outage.log"
test -s "$volume/unclean"
test -s "$volume/db/database.sqlite-journal"
docker exec "$cid" cat /sys/fs/cgroup/memory.events >"$tag.first"
docker kill --signal KILL "$cid" >/dev/null
docker rm "$cid" >/dev/null
cid=
sleep 5
test -s "$volume/db/database.sqlite-journal"
start
probe verify
docker exec "$cid" cat /sys/fs/cgroup/memory.events > "$tag.second"
grep -qx 'oom_kill 0' "$tag.first" && grep -qx 'oom_kill 0' "$tag.second"
