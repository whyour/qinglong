#!/usr/bin/env bash
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
: "${PANEL_IMAGE:?Set PANEL_IMAGE to the Ant Design 6 Qinglong image to test}"
if [[ "$#" -eq 0 ]]; then
  export E2E_OUTPUT_DIR="${E2E_OUTPUT_DIR:-$(mktemp -d "${TMPDIR:-/tmp}/ql-settings-results.XXXXXXXX")}"
  status=0
  bash "$here/run.sh" desktop-inventory mobile-inventory desktop-ops mobile-actions || status=1
  # A fresh panel keeps an earlier desktop save from satisfying the mobile reload assertions.
  E2E_OUTPUT_DIR="$E2E_OUTPUT_DIR/mobile-ops" bash "$here/run.sh" mobile-ops || status=1
  exit "$status"
fi
fixture_dir=$(mktemp -d "${TMPDIR:-/tmp}/ql-settings.XXXXXXXX")
stamp=$(basename "$fixture_dir" | tr '[:upper:]' '[:lower:]')
container="ql-e2e-${stamp//./-}"
volume="$container-data"
network="$container-internal"
relay_network="$container-publish"
relay="$container-forward"
mount_args=()
if [[ -n "${QL_UI_DIST:-}" ]]; then
  QL_UI_DIST=$(cd "$QL_UI_DIST" && pwd)
  export QL_UI_DIST
  test -f "$QL_UI_DIST/index.html"
  mount_args+=(--mount "type=bind,src=$QL_UI_DIST,dst=/ql/static/dist,readonly")
fi
export E2E_OUTPUT_DIR="${E2E_OUTPUT_DIR:-$(mktemp -d "${TMPDIR:-/tmp}/ql-settings-results.XXXXXXXX")}"
printf 'Settings results: %s\n' "$E2E_OUTPUT_DIR"
export E2E_STATE_DIR="$fixture_dir/account"
mkdir -p "$E2E_OUTPUT_DIR"
cleanup(){
  docker container rm --force --volumes "$relay" "$container" >/dev/null 2>&1 || true
  docker network rm "$relay_network" "$network" >/dev/null 2>&1 || true
  docker volume rm "$volume" >/dev/null 2>&1 || true
  rm -rf -- "$fixture_dir"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
docker network create --internal --label qinglong.e2e=settings "$network" >/dev/null
docker network create --label qinglong.e2e=settings "$relay_network" >/dev/null
docker volume create --label qinglong.e2e=settings "$volume" >/dev/null
docker run -d --name "$container" --network "$network" --cpus "${E2E_CPUS:-1}" --memory "${E2E_MEMORY:-512m}" ${mount_args[@]+"${mount_args[@]}"} --label qinglong.e2e=settings -v "$volume:/ql/data" \
  -e TZ=UTC "$PANEL_IMAGE" >/dev/null
docker run -d --name "$relay" --label qinglong.e2e=settings --network "$relay_network" \
  --entrypoint node --mount "type=bind,src=$here/relay.cjs,dst=/tmp/settings-relay.cjs,readonly" \
  -e "PANEL_CONTAINER=$container" -p "127.0.0.1:${E2E_PORT:-}:5700" "$PANEL_IMAGE" /tmp/settings-relay.cjs >/dev/null
docker network connect "$network" "$relay"
endpoint=$(docker port "$relay" 5700/tcp | head -1)
[[ "$endpoint" = 127.0.0.1:* ]] || { echo "Expected a loopback port for the isolated relay" >&2; exit 1; }
export PANEL_URL="http://$endpoint"
for ((i=0;i<120;i++)); do
  if curl --noproxy "*" -fsS --max-time 2 "$PANEL_URL/api/system" >"$fixture_dir/public.json" 2>/dev/null && grep -q 'isInitialized' "$fixture_dir/public.json"; then break; fi
  sleep 1
done
node -e "const s=require(process.argv[1]);if(s.data?.isInitialized!==false)throw Error('expected uninitialized isolated instance')" "$fixture_dir/public.json"
docker exec "$container" sh -c 'printf "%s\n" "Acquire::http::Proxy::127.0.0.1 \"DIRECT\";" > /etc/apt/apt.conf.d/99-settings-e2e'
node "$here/verify-ui.mjs" "$container"
docker cp "$here/local-debian.sources" "$container:/etc/apt/sources.list.d/debian.sources"
docker cp "$here/seed.py" "$container:/tmp/settings-seed.py"
docker exec "$container" python3 /tmp/settings-seed.py
docker cp "$here/fixture.cjs" "$container:/tmp/settings-fixture.cjs"
docker exec -d "$container" node /tmp/settings-fixture.cjs
docker exec "$container" sh -c 'n=0; until curl --noproxy "*" -fsS http://127.0.0.1:17641/ready >/dev/null; do n=$((n+1)); test "$n" -lt 30 || exit 1; sleep 1; done'
status=0
for scope in "$@"; do
  node "$here/settings.mjs" "$scope" || status=1
done
docker exec "$container" node -e "const fs=require('fs');const rows=fs.readFileSync('/tmp/settings-event-log','utf8').trim().split('\n').map(x=>JSON.parse(x));const count=rows.filter(x=>x.route==='/notify'&&x.query).length;process.stdout.write(JSON.stringify({localWebhookRequests:count}))" >"$E2E_OUTPUT_DIR/local-notification.json"
exit "$status"
