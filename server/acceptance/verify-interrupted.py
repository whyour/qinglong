"""Remove exit proofs on a disposable volume only, then reconcile without re-execution."""
from pathlib import Path
import json
import re
import secrets
import subprocess
import sys
import time

if not __debug__:
    raise SystemExit("Enable assertions")
image, = sys.argv[1:]
assert re.fullmatch(r"sha256:[0-9a-f]{64}", image)
label = "ql-small-" + secrets.token_hex(16)
volume = label + "-exit"
args = ["--network=none", "--pull=never", "--memory=1g", "--memory-swap=1g", "--cpus=1",
        "--label", "ql.check=" + label, "-v", volume + ":/ql/data", "-e", "QL_ACCEPTANCE=" + label]
panel = ["-e", "JWT_SECRET=" + secrets.token_hex(32), "-e", "QL_TEST_PASS=" + secrets.token_hex(16) + "Ab1",
         "-e", "QL_SCHEDULER=node", "-e", "QL_RUST_NODE_TAKEOVER=offline"]
db = "/ql/data/db/database.sqlite"
common = (Path(__file__).parent / "cases/common.py").read_text()
ids = []


def docker(*cmd, body=None):
    return subprocess.check_output(["docker", *cmd], text=True, input=body, timeout=90).strip()


def inspect(cid):
    spec, = json.loads(docker("inspect", cid))
    assert spec["Id"] == cid and spec["Image"] == image and spec["Config"]["Labels"]["ql.check"] == label
    mount, = spec["Mounts"]
    assert mount["Name"] == volume and mount["Destination"] == "/ql/data"
    return spec["State"]


def start():
    assert not docker("ps", "-q", "--filter", "volume=" + volume)
    cid = docker("run", "-d", *args, *panel, image)
    ids.append(cid)
    for _ in range(60):
        state = inspect(cid)
        assert state["Running"] and not state["OOMKilled"]
        if state["Health"]["Status"] == "healthy":
            return cid
        time.sleep(1)
    raise TimeoutError()


def offline(body):
    assert not docker("ps", "-q", "--filter", "volume=" + volume)
    return json.loads(docker("run", "-i", "--rm", *args, "--entrypoint", "python3", image,
                             "-I", "-", body=inspect_db + body))


def retire(cid):
    # Wait for Docker to detach this panel before checking for other volume users.
    exit_code = int(docker("wait", cid))
    state = inspect(cid)
    assert state["Status"] == "exited" and not state["Running"] and not state["OOMKilled"], state
    assert state["ExitCode"] == exit_code
    docker("rm", cid)
    ids.remove(cid)


def resolve(*options, reject=False, offline=True):
    cmd = ["docker", "run", "--rm", *args, "--entrypoint", "/ql/bin/qinglong-runtime-shadow"]
    if offline:
        cmd += ["-e", "QL_RUST_NODE_TAKEOVER=offline"]
    result = subprocess.run([*cmd, image, "--interrupted", db, *map(str, options)],
                            capture_output=True, text=True, timeout=30)
    if reject:
        assert result.returncode == 1 and "Error:" in result.stderr, result
        return result.stderr.strip()[:140]
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)


inspect_db = """
import json, os, sqlite3
from pathlib import Path
assert Path('/.dockerenv').is_file() and os.environ['QL_ACCEPTANCE'].startswith('ql-small-')
root = Path('/ql/data')
db = sqlite3.connect('file:/ql/data/db/database.sqlite?mode=ro', uri=True)
assert db.execute('pragma integrity_check').fetchone() == ('ok',)
assert db.execute('pragma foreign_key_check').fetchall() == []
"""
launch = r"""
call("system/config/cron-concurrency", {"cronConcurrency":3}, "PUT")
ids = []
for name,code in [("copy",0),("lost",17),("success",0)]:
    content = "#!/bin/bash\necho "+name+" >> /ql/data/events\nsleep 8\nexit "+str(code)+"\n"
    call("scripts",dict(filename=name+".sh", path="", content=content),"POST")
    cmd = "task "+name+".sh"
    call("crons",dict(name=name, command=cmd, schedule="0 0 29 2 *"),"POST")
    ids.append(db.execute("select id from Crontabs where name=?", [name]).fetchone()[0])
call("crons/run",ids,"PUT")
for _ in range(200):
    if (root/"events").is_file() and len((root/"events").read_text().splitlines()) == 3:
        break
    time.sleep(.05)
assert db.execute("select count(*) from CronTriggers where state='running'").fetchone() == (3,), db.execute("select state,reason,exit_code from CronTriggers").fetchall()
db.execute("BEGIN IMMEDIATE")
triggers = [r[0] for r in db.execute("select id from CronTriggers")]
for _ in range(1300):
    if all((root/"db/cron-exits"/t).is_file() for t in triggers):
        print("fenced", flush=True)
        time.sleep(25)
        break
    time.sleep(.02)
"""
remove = """
directory = root/'db/cron-exits'
saved = root/'test-saved'
saved.mkdir()
seen = {}
for name, ident in db.execute("select c.name,t.id from CronTriggers t join Crontabs c on t.cron_id=c.id where t.state='running'"):
    receipt = json.loads((directory/ident).read_text())
    files = [f for f in directory.iterdir() if f.name==ident or f.name.startswith('.pending.'+ident+'.')]
    assert len(files)>=2
    for f in files:
        if f.name==ident or name!='copy':
            f.rename(saved/f.name)
    seen[name]=[ident, receipt['code'], receipt['time'], len(files)]
assert len(seen)==3
print(json.dumps(seen))
"""
read = """
print(json.dumps(dict(
 rows=db.execute("select c.name,t.state,t.exit_code,t.counted,i.status,i.exit_code from CronTriggers t join Crontabs c on t.cron_id=c.id join RunningInstances i on i.id=t.instance_id order by c.name").fetchall(),
 marks=sorted((root/'events').read_text().splitlines()),
 totals=db.execute("select sum(run_count),sum(success_count),sum(fail_count) from CrontabStats").fetchone(),
 audit=db.execute("select reference,exit_code from RustCronResolutions order by reference").fetchall())))
"""
assert volume not in docker("volume", "ls", "-q").splitlines()
assert docker("volume", "create", "--label", "ql.check="+label, volume) == volume
try:
    cid = start()
    proc = subprocess.Popen(["docker", "exec", "-i", cid, "python3", "-I", "-", "node"],
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    try:
        proc.stdin.write(common + launch)
        proc.stdin.close()
        assert proc.stdout.readline().strip() == "fenced"
        docker("kill", cid)
    finally:
        proc.wait(timeout=45)
    retire(cid)
    evidence = offline(remove)
    print(json.dumps({"captured":evidence}), flush=True)
    cid = start()
    pending = resolve()
    print(json.dumps({"pending":pending}), flush=True)
    assert len(pending)==2
    decisions = []
    for task in ("lost","success"):
        ident, code, end, copies = evidence[task]
        assert code == (17 if task=="lost" else 0)
        item, = [row for row in pending if row["trigger"]==ident]
        decisions.append(["resolve", ident, item["instance"], item["startedMs"], code, end, "fixture-"+task])
    first = decisions[0]
    print(resolve(*first, reject=True), flush=True)
    docker("stop","-t","14",cid)
    retire(cid)
    print(resolve(*first, reject=True, offline=False))
    for index, value in [(2,first[2]+10),(3,first[3]+1),(5,first[3]-1)]:
        wrong = first.copy()
        wrong[index] = value
        print(resolve(*wrong, reject=True))
    assert resolve()==pending
    for decision in decisions:
        assert resolve(*decision)["changed"]
        assert not resolve(*decision)["changed"]
        conflict = decision.copy()
        conflict[4] = 2
        print(resolve(*conflict, reject=True))
    assert resolve()==[]
    result = offline(read)
    print(json.dumps(result), flush=True)
    assert result == dict(rows=[["copy","finished",0,1,1,0],["lost","failed",17,1,3,17],
                                ["success","finished",0,1,1,0]], marks=["copy","lost","success"],
                          totals=[3,2,1],audit=[["fixture-lost",17],["fixture-success",0]])
    cid = start()
    docker("stop","-t","14",cid)
    retire(cid)
    assert offline(read) == result
    print("restart stable")
finally:
    for cid in reversed(ids):
        inspect(cid)
        docker("rm", "-fv", cid)
    assert docker("volume", "inspect", "--format", '{{index .Labels "ql.check"}}', volume) == label
    docker("volume", "rm", volume)
