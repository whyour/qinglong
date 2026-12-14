#!/usr/bin/env bash
# Run only on the isolated dev host with two trusted, locally built outputs.
set -euo pipefail
[[ $PWD == "${QL_DEV_FIXTURE:?}" && ( $PWD == /tmp/ql-rustpanel.* || $PWD == /tmp/ql-native.????????/suite.* ) ]]
[[ $# == 3 && ( $1 == 256 || $1 == 384 || $1 == 512 || $1 == 1024 ) ]]
mem=$1
root=$(mktemp -d "$PWD/test$mem.XXXXXXXX")
cid=
bundle_cleanup() {
  if [[ -n $cid ]]; then
    docker logs --tail 20 "$cid" >"$root/panel.log" 2>&1 || true
    docker rm -fv "$cid" >/dev/null
  fi
  echo "Temporary test volume $root"
}
trap bundle_cleanup EXIT
mkdir "$root"/{data,packages}
for output in "$2" "$3"; do
  records=("$output"/*.tar.gz.json)
  [[ ${#records[@]} == 1 && -s ${records[0]} ]]
  file=${records[0]%.json}
  [[ -s $file ]]
  ln "$(realpath "$file")" "$root/packages/$(basename "$file")"
  cp "$file.json" "$root/packages/$(basename "$file").json"
done
# 512 MiB uses an index on loopback, 1 GiB uses a local file. Each starts
# from one real package, installs the other, then returns via the other API.
python3 - "$root" "$2" "$3" <<'PY'
import hashlib, json, pathlib, sys, tarfile
root=pathlib.Path(sys.argv[1])
records=[]
for source in sys.argv[2:]:
    record=json.loads(next(pathlib.Path(source).glob('*.tar.gz.json')).read_text())
    assert record['format']==2 and pathlib.Path(record['filename']).name==record['filename']
    f=root/'packages'/record['filename']
    assert f.stat().st_size==record['size'] and hashlib.sha256(f.read_bytes()).hexdigest()==record['sha256']
    with tarfile.open(f) as archive:
        build=json.load(archive.extractfile('qinglong/static/build-info.json'))
    assert not build['dirty'] and build['sourceCommit']==record['sourceCommit']
    record['native']=build['files']['build/qinglong-runtime-shadow']
    records.append(record)
assert records[0]['native']!=records[1]['native'] and records[0]['sourceCommit']!=records[1]['sourceCommit']
assert records[0]['target']==records[1]['target']
(root/'packages/records.json').write_text(json.dumps(records))
PY
first=("$2"/*.tar.gz)
tar -xzf "${first[0]}" -C "$root" --no-same-owner
mv "$root/qinglong/source" "$root/app"
mv "$root/qinglong/static" "$root/app/static"
cp "$root/app/.env.example" "$root/app/.env"
mkdir -p "$root/app/data" "$root/data/config"
: > "$root/data/config/config.sh"
export JWT_SECRET=$(openssl rand -hex 48)
name=$(printf 'ql-bundle-%s-%s' "$mem" "${PWD##*.}" | tr '[:upper:]' '[:lower:]')
opts=(-e QL_RUST_BIN=/ql/static/build/qinglong-runtime-shadow -e QL_UPGRADE_INDEX_URL=http://127.0.0.1:18971/latest.json)
if [[ $mem != 512 ]]; then
  opts=(-e QL_UPGRADE_FILE=/ql/data/input.tar.gz)
fi
cid=$(docker run -d --name "$name" --network none --cpus 1 --memory "${mem}m" --memory-swap "${mem}m" \
  --no-healthcheck -v "$root/app:/ql" -v "$root/data:/ql/data" -v "$root/packages:/packages:ro" \
  -v "$PWD/runtime-shadow/bundle-contract.py:/driver.py:ro" -w /ql --entrypoint bash \
  -e QL_TEST_LOAD_MIB -e QL_TEST_LEGACY_RECEIPT -e QL_TEST_NATIVE_ONLY -e JWT_SECRET -e QL_RUST_PANEL=1 -e QL_SCHEDULER=node -e QL_BRANCH=develop -e QlBaseUrl=/panel/ \
  -e BIND_HOST=127.0.0.1 -e QL_DIR=/ql -e QL_DATA_DIR=/ql/data -e TZ=UTC -e NODE_ENV=production \
  "${opts[@]}" "${QL_BUNDLE_BASE_IMAGE:?}" /ql/docker/docker-entrypoint.sh)
for phase in apply reopen; do
  if [[ $phase == reopen ]]; then
    if [[ -n ${QL_TEST_RESTARTS:-} ]]; then
      python3 runtime-shadow/probe-restarts.py "$cid" "$root" "$QL_TEST_RESTARTS"
    fi
    wc -l < "$root/data/starts" > "$root/data/before-reopen"
    docker restart -t 18 "$cid" >/dev/null
  fi
  docker exec "$cid" python3 -u /driver.py "$phase" "$mem"
  docker exec "$cid" cat /sys/fs/cgroup/memory.events > "$root/$phase.events"
  grep -qx 'oom 0' "$root/$phase.events"
  grep -qx 'oom_kill 0' "$root/$phase.events"
done
if [[ ${QL_TEST_LEGACY_RECEIPT:-} == 1 ]];then
  cp "$root/data/proof.json" "$PWD/legacy$mem.json"
else
  cp "$root/data/proof.json" "$PWD/bundle$mem.json"
fi
if [[ -n ${QL_TEST_SOAK_SECONDS:-} ]]; then
  docker exec -i "$cid" python3 -u - < runtime-shadow/supervisor-contract.py
  docker exec -i "$cid" python3 -u - "$QL_TEST_SOAK_SECONDS" < runtime-shadow/scheduler-soak.py
  cp "$root/data/soak.json" "$PWD/soak.json"
fi
echo "Native platform package $mem OK"
