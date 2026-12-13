#!/usr/bin/env bash
# Run from an isolated env-access dev directory. No real host data or network.
set -euo pipefail
[[ "$PWD" == "${QL_DEV_FIXTURE:?}" && "$PWD" == /tmp/ql-rustpanel.* ]]
mem=$1
[[ $mem == 512 || $mem == 1024 ]]
name=$(printf 'ql-rustpanel-release%s-%s' "$mem" "${PWD##*.}" | tr '[:upper:]' '[:lower:]')
export JWT_SECRET=$(openssl rand -hex 48)
cid=$(docker run -d --network none --cpus 1 --memory "${mem}m" --memory-swap "${mem}m" --no-healthcheck --name "$name" \
  --entrypoint bash -v "$PWD:/work:ro" -e JWT_SECRET -e QL_DIR=/ql -e QL_DATA_DIR=/ql/data -e QL_SCHEDULER=node \
  -e QL_RUST_BIN=/work/target/release/native-a -e QL_RUST_PANEL=1 -e BIND_HOST=127.0.0.1 -e QlBaseUrl=/panel/ -e TZ=UTC \
  whyour/qinglong:debian-dev -ec '
    mkdir -p /ql/data/bin /ql/cli/src/internal
    cp -R /work/base/cli/src/internal/maintenance /ql/cli/src/internal/
    printf "#!/bin/sh\\necho invoked >> /ql/data/unexpected\\nexit 99\\n" >/ql/data/bin/pm2
    printf "#!/bin/sh\\necho \"\$QL_TRIGGER_ID\" >> /ql/data/starts\\n" >/ql/data/bin/task
    real_node=$(command -v node)
    cat >/ql/data/bin/node <<NODE
#!/bin/bash
if [[ \$1 == -e && \$3 == prepare && -f /ql/data/hold-prepare ]];then
  touch /ql/data/preparing
  exec sleep 180
fi
exec "$real_node" "\$@"
NODE
    chmod 700 /ql/data/bin/*
    export PATH=/ql/data/bin:$PATH
    exec bash /work/docker/docker-entrypoint.sh')
cleanup(){
  docker logs --tail 12 "$cid" 2>&1 | cut -c1-175 || true
  docker rm -fv "$cid" >/dev/null
}
trap cleanup EXIT
for phase in apply crash reopen;do
  if [[ $phase == crash ]];then
    docker kill --signal KILL "$cid" >/dev/null
    docker start "$cid" >/dev/null
  fi
  if [[ $phase == reopen ]];then docker restart -t 15 "$cid" >/dev/null;fi
  docker exec "$cid" node /work/runtime-shadow/release-contract.cjs "$phase"
  docker exec "$cid" cat /sys/fs/cgroup/memory.events >"release$mem.$phase.events"
done
docker exec "$cid" cat /ql/data/release-evidence.json >"release$mem.json.tmp"
mv "release$mem.json.tmp" "release$mem.json"
echo "native release $mem OK"
