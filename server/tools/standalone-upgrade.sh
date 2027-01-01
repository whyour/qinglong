#!/usr/bin/env bash
# Compiled develop -> foreground Rust -> explicit rollback -> ordinary Node.
set -euo pipefail
[[ "$PWD" == "${QL_DEV_FIXTURE:?}" && "$PWD" == /tmp/ql-rustpanel.* ]]
mem=$1
[[ "$mem" == 512 || "$mem" == 1024 ]]
name="ql-rustpanel-upgrade$mem-${PWD##*.}"
name=$(printf %s "$name"|tr '[:upper:]' '[:lower:]')
volume=$(mktemp -d "$PWD/upgrade$mem.XXXXXXXX")
mkdir -p "$volume"/{bin,config,db}
: >"$volume/config/config.sh"
cid=
cleanup(){
  if [[ -n "$cid" ]]; then
    docker logs --tail 8 "$cid" >"$volume/console.log" 2>&1 || true
    docker rm -f "$cid" >/dev/null
  fi
}
trap cleanup EXIT
export JWT_SECRET=$(openssl rand -hex 48)
for role in develop native rollback restart; do
  args=()
  entry=/work/deploy/docker/docker-entrypoint.sh
  case "$role" in
    develop) entry=/work/develop.sh; args=(-v "$PWD/old-panel:/ql/static/build:ro");;
    native) args=(-e QL_RUST_PANEL=1 -e QL_RUST_BIN=/work/build/release/qinglong-server);;
    rollback) args=(-e QL_RUST_ROLLBACK=1 -e QL_RUST_BIN=/work/build/release/qinglong-server -v "$PWD/compiled:/ql/static/build:ro");;
    restart) args=(-v "$PWD/compiled:/ql/static/build:ro");;
  esac
  cid=$(docker run -d --network none --cpus 1 --memory "${mem}m" --memory-swap "${mem}m" --no-healthcheck --name "$name" \
    --entrypoint bash -v "$PWD:/work:ro" -v "$volume:/ql/data" -v "$PWD/extra/node_modules:/ql/static/node_modules:ro" -e JWT_SECRET \
    -e QL_DIR=/ql -e QL_DATA_DIR=/ql/data -e QL_SCHEDULER=node -e BIND_HOST=127.0.0.1 -e BIND_HOST_GRPC=127.0.0.1 -e TZ=UTC -e NODE_ENV=production -e QL_CONTAINER=true \
    "${args[@]}" whyour/qinglong:debian-dev "$entry")
  docker exec -i "$cid" python3 - "$role" <<'PY'
from pathlib import Path
from urllib.request import Request,urlopen
from urllib.error import HTTPError
import sys,time,json,sqlite3,secrets
base=Path('/ql/data')
role=sys.argv[1]
def api(path,method='GET',body=None,token=None):
    headers={'Content-Type':'application/json'}
    if token:headers['Authorization']='Bearer '+token
    req=Request('http://127.0.0.1:5700/api/'+path,headers=headers,method=method,data=None if body is None else json.dumps(body).encode())
    with urlopen(req,timeout=5) as r:
        data=json.load(r)
        assert data['code']==200,(role,path,data['code'])
        return data.get('data')
for i in range(360):
    try:
        if api('health')['services']['grpc']:break
    except Exception as err:last=err
    time.sleep(.25)
else:raise last
native=role=='native'
assert (Path('/proc/1/exe').resolve().name in ('qinglong-server', 'qinglong-runtime-shadow'))==native
assert (base/'config/.rust-scheduler').exists()==native
if native:
    assert all(p.resolve().name not in ['node','pm2'] for p in Path('/proc').glob('[0-9]*/exe'))
if role=='develop':
    creds={'username':'initial','password':secrets.token_hex(14)}
    api('user/init','PUT',creds)
    token=api('user/login','POST',creds)['token']
    (base/'session').write_text(token)
    api('system/config/panel-title','PUT',{'panelTitle':'before'},token)
    api('crons','POST',{'command':'task test','name':'before','schedule':'@once'},token)
    sub=api('subscriptions','POST',{'type':'file','alias':'upgrade','name':'original','url':'https://example.invalid/upgrade.sh','schedule_type':'crontab','schedule':'0 0 1 1 *','autoAddCron':False,'autoDelCron':False},token)
    (base/'sub-id').write_text(str(sub['id']))
token=(base/'session').read_text()
sub_id=int((base/'sub-id').read_text())
sub=api('subscriptions/'+str(sub_id),token=token)
assert sub['alias']=='upgrade' and sub['name']==('original' if role in ('develop','native') else 'rust-edited')
if role in ('rollback','restart'):
    assert sub['is_disabled']==1 and sub['autoDelCron']==0
assert api('user',token=token)['username']=='initial'
assert api('system/config',token=token)['info']['panelTitle']==('before' if role in ('develop','native') else 'after')
db=sqlite3.connect(base/'db/database.sqlite')
row=db.execute("SELECT id,isPinned FROM Crontabs WHERE name='before'").fetchone()
assert row
if native:
    api('system/config/panel-title','PUT',{'panelTitle':'after'},token)
    api('crons/pin','PUT',[row[0]],token)
    assert db.execute('SELECT due FROM RustSubscriptionClock WHERE id=?',(sub_id,)).fetchone()
    api('subscriptions','PUT',{'id':sub_id,'name':'rust-edited','alias':sub['alias'],'type':sub['type'],'url':sub['url']},token)
    api('subscriptions/disable','PUT',[sub_id],token)
    assert not db.execute('SELECT due FROM RustSubscriptionClock WHERE id=?',(sub_id,)).fetchone()
    assert not db.execute('SELECT id FROM RustSubscriptionQueue').fetchone()
    dep=api('dependencies','POST',[{'name':'bash','type':2,'remark':'probe-installed'}],token)[0]
    (base/'dependency-id').write_text(str(dep['id']))
    for i in range(120):
        if api('dependencies/'+str(dep['id']),token=token)['status']==1:break
        time.sleep(.1)
    else:raise AssertionError('installed package probe')
    assert not db.execute('SELECT id FROM RustDependencyQueue').fetchone()
    (base/'session').write_text(token)
if role in ('rollback','restart'):
    # Node initData resets every row and schedules probes five seconds later.
    # HTTP readiness does not imply that the dependency queue has drained.
    for i in range(200):
        dep=api('dependencies/'+(base/'dependency-id').read_text(),token=token)
        if dep['status']==1 and len(dep['log'])>=2:break
        assert dep['status'] in (6,0,1), (role,dep['status'])
        time.sleep(.1)
    else:raise AssertionError('Node did not finish dependency startup')
    assert dep['name']=='bash' and dep['type']==2 and dep['remark']=='probe-installed'
    assert dep['status']==1 and len(dep['log'])>=2
    print(role,'dependency row and log OK')
    assert row[1]==1
    assert not db.execute("SELECT 1 FROM sqlite_master WHERE name IN ('RustCronFence','RustCronProduction','RustCronRollback')").fetchone()
if role=='restart':
    api('subscriptions','DELETE',[sub_id],token)
    assert not db.execute('SELECT 1 FROM Subscriptions WHERE id=?',(sub_id,)).fetchone()
    api('user/logout','POST',{},token)
    try:api('user',token=token)
    except HTTPError as e:assert e.code==401
    else:raise AssertionError('revoked session accepted')
assert db.execute('pragma integrity_check').fetchone()[0]=='ok'
print(role,'session, configuration, subscription, plan and database OK')
PY
  docker exec "$cid" cat /sys/fs/cgroup/memory.events > "$volume/$role.events"
  grep -qx 'oom_kill 0' "$volume/$role.events"
  docker stop -t 9 "$cid" >/dev/null
  docker rm "$cid" >/dev/null
  cid=
done
echo "upgrade $mem OK"
