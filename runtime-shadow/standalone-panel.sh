#!/usr/bin/env bash
# Isolated, network-disabled test on env-access dev.
set -euo pipefail
[[ "$PWD" == "${QL_DEV_FIXTURE:?}" && "$PWD" == /tmp/ql-rustpanel.* ]]
mem=$1
[[ "$mem" == 512 || "$mem" == 1024 ]]
name="ql-rustpanel-cold$mem-${PWD##*.}"
name=$(printf %s "$name" | tr '[:upper:]' '[:lower:]')
volume=$(mktemp -d "$PWD/cold$mem.XXXXXXXX")
mkdir "$volume/bin"
for bin in node pm2; do
  printf '#!/bin/sh\necho invoked >> /ql/data/unexpected\nexit 99\n' > "$volume/bin/$bin"
done
printf '#!/bin/sh\necho "$QL_TRIGGER_ID" >> /ql/data/starts\n' > "$volume/bin/task"
chmod 700 "$volume"/bin/*
cid=
cleanup(){
  if [[ -n "$cid" ]]; then
    docker logs --tail 7 "$cid" 2>&1 | cut -c1-160
    docker rm -f "$cid" >/dev/null
  fi
}
trap cleanup EXIT
export JWT_SECRET=$(openssl rand -hex 48)
for phase in fresh recover corrupt;do
  cid=$(docker run -d --network none --cpus 1 --memory "${mem}m" --memory-swap "${mem}m" --no-healthcheck --name "$name" \
    --entrypoint bash -v "$PWD:/work:ro" -v "$volume:/ql/data" -e JWT_SECRET -e QL_DIR=/ql -e QL_DATA_DIR=/ql/data -e QL_SCHEDULER=node \
    -e QL_RUST_BIN=/work/build/release/qinglong-runtime-shadow -e QL_RUST_PANEL=1 -e BIND_HOST=127.0.0.1 -e QlBaseUrl=/panel/ -e TZ=UTC whyour/qinglong:debian-dev \
    -ec 'export PATH=/ql/data/bin:$PATH; exec bash /work/docker/docker-entrypoint.sh')
  if [[ "$phase" == corrupt ]]; then
    status=$(timeout 20 docker wait "$cid")
    test "$status" != 0
    docker logs "$cid" 2>&1 | grep -F 'inconsistent account snapshots' >/dev/null
    docker rm "$cid" >/dev/null
    cid=
    echo "inconsistent account rejected"
    break
  fi
  docker exec -i "$cid" python3 - "$phase" <<'PY'
from pathlib import Path
from urllib.request import Request,urlopen
from urllib.error import HTTPError
import time,json,sqlite3,re,sys,gzip
root=Path('/ql/data')
def http(path,method='GET',body=None,token='',status=200,headers=None):
    h=dict(headers or {})
    if token:h['Authorization']='Bearer '+token
    if body is not None:h['Content-Type']='application/json'
    req=Request('http://127.0.0.1:5700/panel'+path,method=method,headers=h,data=None if body is None else json.dumps(body).encode())
    try:r=urlopen(req,timeout=4)
    except HTTPError as err:r=err
    assert r.status==status,(method,path,r.status)
    return r.read(),r.headers
def api(*a,**kw):
    result=json.loads(http(*a,**kw)[0])
    assert result['code']==200,(a[0],result.get('code'),result.get('message'))
    return result.get('data')
for i in range(250):
    try:
        if api('/api/health')['services']['grpc']:break
    except Exception as e:err=e
    time.sleep(.25)
else:raise err
assert Path('/proc/1/exe').resolve().name=='qinglong-runtime-shadow'
assert not (root/'config/grpc').exists()
for path in Path('/proc').glob('[0-9]*/exe'):
    assert path.resolve().name not in ('node','pm2')
home,meta=http('/')
assert home==Path('/ql/static/dist/index.html').read_bytes()==http('/login')[0]
http('/',headers={'If-None-Match':meta['etag']},status=304)
http('/%2e%2e/version.yaml',status=404)
http('/api/not-a-route',status=404)
assert b'/panel/' in http('/api/env.js')[0]
assets=[p for p in Path('/ql/static/dist').glob('*.js.gz')]
assert assets
asset=assets[0]
data,meta=http('/'+asset.name[:-3],headers={'Accept-Encoding':'gzip'})
assert meta.get('Content-Encoding')=='gzip' and gzip.decompress(data)==asset.with_suffix('').read_bytes()
http('/api/user',status=401)
auth={'username':'isolated','password':'fixture123456'}
fresh=sys.argv[1]=='fresh'
assert api('/api/system')['isInitialized'] != fresh
if fresh:
    api('/api/user/init','PUT',auth)
    token=api('/api/user/login','POST',auth)['token']
    (root/'session').write_text(token)
    api('/api/system/config/panel-title','PUT',{'panelTitle':' persisted '},token)
    api('/api/crons','POST',{'command':'task fixture','name':'test','schedule':'*/3 * * * * *'},token)
else:
    token=(root/'session').read_text()
assert api('/api/user',token=token)['username']=='isolated'
assert api('/api/system/config',token=token)['info']['panelTitle']=='persisted'
db=sqlite3.connect(root/'db/database.sqlite')
assert db.execute('pragma integrity_check').fetchone()[0]=='ok'
for i in range(160):
    rows=db.execute("SELECT id,scheduled_at,state,counted FROM CronTriggers WHERE scheduled_at IS NOT NULL ORDER BY scheduled_at").fetchall()
    if len(rows)>=(2 if fresh else 5) and all(r[2:]==('finished',1) for r in rows) and db.execute("SELECT min(next_at) FROM RustCronCursors").fetchone()[0]>time.time()*1000+1100:break
    time.sleep(.2)
else:raise AssertionError('timer settlement')
assert (root/'starts').read_text().splitlines()==[r[0] for r in rows]
assert all(b[1]-a[1]==3000 for a,b in zip(rows,rows[1:]))
assert not (root/'unexpected').exists()
if not fresh:
    api('/api/user/logout','POST',{},token)
    http('/api/user',token=token,status=401)
    # Only invalidate this disposable cache, after all successful recovery assertions.
    with sqlite3.connect(root/'db/keyv.sqlite') as cache:
        assert cache.execute("UPDATE keyv SET value=json_set(value,'$.value.username','diverged') WHERE key='keyv:authInfo'").rowcount==1
print(sys.argv[1],'Rust PID 1, UI + auth + timer passed, contiguous slots',len(rows))
PY
  docker exec "$cid" cat /sys/fs/cgroup/memory.events >"$volume/$phase.events"
  grep -qx 'oom_kill 0' "$volume/$phase.events"
  if [[ "$phase" == fresh ]]; then
    docker kill --signal KILL "$cid" >/dev/null
    sleep 7
  else
    docker stop -t 12 "$cid" >/dev/null
    test "$(docker inspect -f '{{.State.ExitCode}}' "$cid")" = 0
  fi
  docker rm "$cid" >/dev/null
  cid=
done
echo "cold panel $mem OK"
