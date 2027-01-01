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
cat > "$volume/bin/ql" <<'SH'
#!/bin/bash
set -eu
[[ "$1" == raw ]]
echo "$SUB_ID" >> /ql/data/subscriptions.started
if [[ "$2" == */inflight.sh ]]; then exec sleep 180; fi
SH
cat > "$volume/bin/pnpm" <<'SH'
#!/bin/bash
set -eu
if [[ "$1" == ls ]];then
  if [[ -e /ql/data/hold-refresh ]];then
    touch /ql/data/checking
    exec sleep 180
  fi
  exit 0
fi
[[ "$1" == add && "$2" == -g ]]
echo "$3" >> /ql/data/dep.started
if [[ "$3" == busy-fixture ]]; then exec sleep 180;fi
SH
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
    -e QL_RUST_BIN=/work/build/release/qinglong-server -e QL_RUST_PANEL=1 -e BIND_HOST=127.0.0.1 -e QlBaseUrl=/panel/ -e TZ=UTC whyour/qinglong:debian-dev \
    -ec 'export PATH=/ql/data/bin:$PATH; exec bash /work/deploy/docker/docker-entrypoint.sh')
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
assert Path('/proc/1/exe').resolve().name in ('qinglong-server', 'qinglong-runtime-shadow')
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
# Check the native credential before any task can repair it via Node.
import hashlib
credential=root/'config/token.json'
assert credential.is_file() and not credential.is_symlink()
assert credential.stat().st_mode & 0o777 == 0o600
system=json.loads(credential.read_text())
assert system['value'] and system['expiration']>time.time()
digest=hashlib.sha256(system['value'].encode()).hexdigest()
if fresh:
    (root/'system-digest').write_text(digest)
else:
    assert digest==(root/'system-digest').read_text()
api('/open/crons',token=system['value'])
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
dep='/api/dependencies'
if fresh:
    ids=[r['id'] for r in api(dep,'POST',[{'name':name,'type':0} for name in ['first-fixture','busy-fixture','queued-fixture']],token)]
    for i in range(120):
        if (root/'dep.started').exists() and 'busy-fixture' in (root/'dep.started').read_text():break
        time.sleep(.1)
    else:raise AssertionError('dependency did not launch')
    assert [r[0] for r in db.execute("SELECT status FROM Dependences ORDER BY id")]==[1,0,6]
    (root/'hold-refresh').touch()
    job=api(dep+'/refresh','POST',{'type':'nodejs'},token)
    for i in range(100):
        if (root/'checking').exists():break
        time.sleep(.1)
    else:raise AssertionError('refresh did not launch')
    (root/'hold-refresh').unlink()
    (root/'dep-job').write_text(job['id'])
else:
    for i in range(120):
        if not db.execute("SELECT 1 FROM RustDependencyQueue").fetchone():break
        time.sleep(.1)
    assert [r[0] for r in db.execute("SELECT status FROM Dependences ORDER BY id")]==[1,2,1]
    assert 'interrupted' in db.execute("SELECT log FROM Dependences WHERE name='busy-fixture'").fetchone()[0]
    assert api(dep+'/refresh/active',token=token) is None
    assert api(dep+'/refresh/'+(root/'dep-job').read_text(),token=token)['state']=='failed'
    assert (root/'dep.started').read_text().splitlines()==['first-fixture','busy-fixture','queued-fixture']
    print('interrupted dependency not replayed, queued once, stale refresh failed')
route='/api/subscriptions'

trace=root/'subscriptions.started'
if fresh:
    sub={'type':'file','alias':'periodic','url':'https://example.invalid/periodic.sh','schedule_type':'interval','interval_schedule':{'type':'seconds','value':5}}
    periodic=api(route,'POST',sub,token)['id']
    pending=api(route,'POST',{'type':'file','alias':'inflight','url':'https://example.invalid/inflight.sh','schedule_type':'crontab','schedule':'0 0 1 1 *'},token)['id']
    queued=api(route,'POST',{'type':'file','alias':'deferred','url':'https://example.invalid/deferred.sh','schedule_type':'crontab','schedule':'0 0 1 1 *'},token)['id']
    (root/'sub.ids').write_text(json.dumps([periodic,pending,queued]))
    api(route+'/run','PUT',[pending],token)
    before=0
else:
    periodic,pending,queued=json.loads((root/'sub.ids').read_text())
    before=trace.read_text().splitlines().count(str(periodic))
    assert db.execute('SELECT started FROM RustSubscriptionQueue WHERE id=?',(pending,)).fetchone()==(2,)
    for suffix in ['/run','/stop']:
        http(route+suffix,'PUT',[pending],token,status=409)
    http(route+'/status','PUT',{'ids':[pending],'pid':'1234','status':'1'},token,status=409)
for i in range(150):
    found=trace.read_text().splitlines() if trace.exists() else []
    idle=db.execute('SELECT status FROM Subscriptions WHERE id=?',(periodic,)).fetchone()==(1,)
    if idle and found.count(str(periodic))>before and found.count(str(pending))==1:break
    time.sleep(.1)
else:raise AssertionError('subscription timer or duplicate inflight launch')
if not fresh:
    api(route+'/disable','PUT',[periodic],token)
    assert not db.execute('SELECT 1 FROM RustSubscriptionClock WHERE id=?',(periodic,)).fetchone()
    assert trace.read_text().splitlines().count(str(pending))==1
    assert trace.read_text().splitlines().count(str(queued))==1
    assert not db.execute('SELECT 1 FROM RustSubscriptionQueue WHERE id=?',(queued,)).fetchone()
    print('subscription timer restored, queued pull executed once, in-flight pull quarantined, no replay')

for i in range(160):
    # Inject the crash while only the long pull owns a child. The periodic
    # job must have settled, with enough time to stop the container.
    if fresh and not db.execute('SELECT 1 FROM Subscriptions s JOIN RustSubscriptionClock c ON s.id=c.id WHERE s.id=? AND s.status=1 AND c.due>?',(periodic,time.time()*1000+2500)).fetchone():
        time.sleep(.1)
        continue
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
    # Simulate a lost cache after the DB commit on this stopped volume.
    test -f "$volume/config/token.json"
    unlink "$volume/config/token.json"
    # Seed the committed but unclaimed queue state in this stopped fixture.
    python3 - "$volume" <<'SUBPY'
import json, sqlite3, sys, time
from pathlib import Path
root=Path(sys.argv[1])
periodic,pending,queued=json.loads((root/'sub.ids').read_text())
with sqlite3.connect(root/'db/database.sqlite') as db:
    assert db.execute('SELECT id,started FROM RustSubscriptionQueue').fetchall()==[(pending,1)]
    db.execute('INSERT INTO RustSubscriptionQueue(id,queued) VALUES(?,?)',(queued,int(time.time()*1000)))
    db.execute('UPDATE Subscriptions SET status=3 WHERE id=?',(queued,))
SUBPY
    sleep 7
  else
    docker stop -t 12 "$cid" >/dev/null
    test "$(docker inspect -f '{{.State.ExitCode}}' "$cid")" = 0
  fi
  docker rm "$cid" >/dev/null
  cid=
done
echo "cold panel $mem OK"
