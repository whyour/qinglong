#!/usr/bin/env bash
# Run serially on env-access dev in the standalone-upgrade fixture directory.
# No bind mount of the user's data, no internet, fresh accounts for each run.
set -euo pipefail
[[ $PWD == "${QL_DEV_FIXTURE:?}" && $PWD == /tmp/ql-rustpanel.* ]]
mem=$1
role=$2
[[ $mem == 512 || $mem == 1024 ]]
[[ $role == develop || $role == native ]]
name=$(printf 'ql-rustpanel-bench%s%s-%s' "$role" "$mem" "${PWD##*.}" | tr '[:upper:]' '[:lower:]')
volume=$(mktemp -d "$PWD/bench$mem-$role.XXXXXXXX")
mkdir -p "$volume"/{bin,config,db}
: >"$volume/config/config.sh"
export JWT_SECRET=$(openssl rand -hex 48)
entry=/work/develop.sh
args=(-v "$PWD/old-panel:/ql/static/build:ro")
if [[ $role == native ]];then
  args=(-e QL_RUST_PANEL=1 -e QL_RUST_BIN=/work/build/release/qinglong-server)
  entry=/work/deploy/docker/docker-entrypoint.sh
fi
start=$(date +%s%3N)
cid=$(docker run -d --network none --cpus 1 --memory "${mem}m" --memory-swap "${mem}m" --no-healthcheck --name "$name" \
  --entrypoint bash -v "$PWD:/work:ro" -v "$PWD/server/benchmark:/bench:ro" -v "$volume:/ql/data" -v "$PWD/extra/node_modules:/ql/static/node_modules:ro" -e JWT_SECRET \
  -e QL_DIR=/ql -e QL_DATA_DIR=/ql/data -e QL_SCHEDULER=node -e BIND_HOST=127.0.0.1 -e BIND_HOST_GRPC=127.0.0.1 -e TZ=UTC -e NODE_ENV=production -e QL_CONTAINER=true \
  "${args[@]}" whyour/qinglong:debian-dev -ec 'export PATH=/ql/data/bin:$PATH;exec bash "$1"' bash "$entry")
cleanup(){
  docker logs --tail 12 "$cid" >"$volume/console.log" 2>&1 || true
  docker rm -fv "$cid" >/dev/null
}
trap cleanup EXIT
docker exec -i "$cid" python3 - "$role" "$mem" "$start" <<'PY'
from pathlib import Path
from urllib.request import Request,urlopen
import json,os,hashlib,secrets,sqlite3,statistics,sys,time
role,mb,start=sys.argv[1:]
base=Path('/ql/data')
cg=Path('/sys/fs/cgroup')
def api(route,body=None,token=None):
    headers={'Content-Type':'application/json'}
    if token:headers['Authorization']='Bearer '+token
    method='GET' if body is None else 'PUT' if route in ('user/init','system/config/cron-concurrency') else 'POST'
    req=Request('http://127.0.0.1:5700/api/'+route,headers=headers,method=method,data=None if body is None else json.dumps(body).encode())
    with urlopen(req,timeout=6) as r:
        data=json.load(r)
        assert data['code']==200,(role,route,data['code'])
        return data.get('data')
def counters(file):
    return {k:int(v) for k,v in [s.split() for s in (cg/file).read_text().splitlines()]}
def cpu():
    return counters('cpu.stat')['usage_usec']/1000-time.process_time()*1000
def memory():
    pss=rss=0
    for proc in Path('/proc').glob('[0-9]*'):
        if proc.name==str(os.getpid()):continue
        try:
            stats=(proc/'smaps_rollup').read_text().splitlines()
        except (FileNotFoundError,ProcessLookupError):continue
        for row in stats:
            if row.startswith('Pss:'):pss+=int(row.split()[1])
            if row.startswith('Rss:'):rss+=int(row.split()[1])
    assert pss>0
    return pss/1024,rss/1024
for i in range(900):
    try:
        if api('health')['services']['grpc']:break
    except Exception as e:last=e
    time.sleep(.1)
else:raise last
startup=round(time.time()*1000)-int(start)
assert int((cg/'memory.max').read_text())==int(mb)*1048576
creds={'username':'isolated','password':secrets.token_hex(18)}
api('user/init',creds)
token=api('user/login',creds)['token']
time.sleep(12)
if role=='native':
    assert Path('/proc/1/exe').resolve().name in ('qinglong-server', 'qinglong-runtime-shadow')
    assert all(p.resolve().name not in ['node','pm2'] for p in Path('/proc').glob('[0-9]*/exe'))
idle=cpu()
points=[]
for i in range(6):
    points.append(memory())
    time.sleep(1)
idle_cpu=cpu()-idle
print(role,'idle',points,'startup',startup,flush=True)
db=sqlite3.connect(base/'db/database.sqlite')
api('system/config/cron-concurrency',{'cronConcurrency':4},token)
assert api('system/config',token=token)['effectiveCronConcurrency']==4
tasks=json.loads(Path('/bench/tasks.json').read_text())
assert len(tasks)==48
commands={'js':'node /bench/task.cjs','python':'python3 /bench/task.py','shell':'bash /bench/task.sh'}
due=int(time.time())+18
schedule=' '.join(map(str,[*time.gmtime(due)[3:6][::-1],time.gmtime(due).tm_mday,time.gmtime(due).tm_mon,'*']))
for item in tasks:
    command='{} {} {}'.format(commands[item['language']],item['id'],item['steps'])
    api('crons',{'command':command,'name':item['id'],'schedule':schedule},token)
assert time.time()<due-1
time.sleep(due-.25-time.time())
first=cpu()
lead=round((due-time.time())*1000)
assert 0<lead<=300
for i in range(1200):
    rows=db.execute("SELECT c.name,t.scheduled_at,t.state,t.exit_code,t.counted,t.id,c.id FROM CronTriggers t JOIN Crontabs c ON t.cron_id=c.id WHERE c.name LIKE 'runtime-%'").fetchall()
    if len(rows)>=48 and all(r[2]=='finished' for r in rows):break
    time.sleep(.05)
else:raise AssertionError(('settlement',len(rows),rows[:2]))
used=cpu()-first
wall=round((time.time()-due)*1000)
assert len(rows)==len(set(r[0] for r in rows))==48
for name,ts,state,exit_code,counted,key,task in rows:
    assert (ts,state,exit_code,counted)==(due*1000,'finished',0,1),(name,ts,state,exit_code,counted)
    expected=json.dumps([str(task),0,schedule,ts],separators=(',',':'))
    assert key==hashlib.sha256(expected.encode()).hexdigest(),name
logs={t['id']:[] for t in tasks}
for file in (base/'log').rglob('*.log'):
    for line in file.read_text(errors='replace').splitlines():
        if line.startswith(('START runtime-','LINE runtime-','DONE runtime-')):
            kind,name,*args=line.split()
            logs[name].append([kind,*args])
digests=[]
delays=[]
for name,lines in logs.items():
    assert len(lines)==34 and lines[0][0]=='START' and lines[-1]==['DONE'],(name,len(lines))
    delays.append(round(int(lines[0][1])/1000-due*1000,3))
    digest=lines[1][2]
    assert lines[1:-1]==[['LINE',str(i),digest] for i in range(32)]
    digests.append(name+':'+digest)
normalized=hashlib.sha256('\n'.join(sorted(digests)).encode()).hexdigest()
assert normalized=='b610dd73cdc23cfcfde7be8a1106d6cadad0fb21e63dfdb87c6203b1f629b962'
delays.sort()
assert delays[0]>=0
events=counters('memory.events')
assert events['oom']==events['oom_kill']==0
report=dict(role=role,mem=int(mb),startup_ms=startup,pss_mib=statistics.median(r[0] for r in points),rss_mib=statistics.median(r[1] for r in points),idle_cpu_ms_per_second=idle_cpu/6,batch_cpu_ms=used,lead_ms=lead,wall_ms=wall,first4_ms=delays[3],p50_ms=statistics.median(delays),p95_ms=delays[45],delays_ms=delays,settled=len(rows),oom=events['oom'],logs=normalized)
print(json.dumps(report))
(base/'benchmark.json').write_text(json.dumps(report))
PY
cp "$volume/benchmark.json" "bench$mem-$role.json"
