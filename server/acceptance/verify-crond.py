"""Run an offline BusyBox schedule through three cold ownership changes on x64."""
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import tempfile
import time

if not __debug__ or os.environ["TARGET_NAME"] != "x64-musl":
    raise SystemExit("Requires the x64 Alpine image pair and Python assertions")

proof = Path(sys.argv[1])
pair = json.loads((proof / "image.json").read_text())
old = sys.argv[2]
assert re.fullmatch(r"sha256:[a-f0-9]{64}", old) and old != pair["image"]
assert pair["role"] == "rust" and pair["revision"] == os.environ["SOURCE_COMMIT"]
assert pair["probe"]["target"] == "linux-x64-musl"
label = "ql-small-" + secrets.token_hex(16)
settings = ["--network=none", "--pull=never", "--cpus=1", "--memory=1g", "--memory-swap=1g",
            "--label", "ql.check=" + label, "-e", "QL_ACCEPTANCE=" + label, "-e", "TZ=UTC",
            "-e", "QL_SCHEDULER=system", "-e", "QL_TEST_PASS=" + secrets.token_hex(16) + "Ab1",
            "-e", "JWT_SECRET=" + secrets.token_hex(32)]
containers = []
volumes = {}
results = []


def docker(*args):
    return subprocess.check_output(["docker", *args], text=True, timeout=120).strip()


def container(cid):
    spec = json.loads(docker("container", "inspect", cid))[0]
    assert spec["Id"] == cid and "QL_ACCEPTANCE=" + label in spec["Config"]["Env"]
    assert spec["HostConfig"]["NetworkMode"] == "none"
    return spec


def handback():
    tool = Path(__file__).resolve().parents[1] / "tools/legacy-handoff.sh"
    env = {**os.environ, "QL_HANDOFF_NETWORK": "none", "QL_HANDOFF_CPUS": "1",
           "QL_HANDOFF_MEMORY": "1g", "QL_HANDOFF_PUBLISH": "", "QL_HANDOFF_CRONTABS": ""}
    with tempfile.NamedTemporaryFile(mode="w") as cfg:
        for i, arg in enumerate(settings):
            if arg == "-e":
                cfg.write(settings[i+1] + "\n")
        cfg.flush()
        cmd = ["bash", str(tool), pair["image"], old, volumes["/ql/data"], cfg.name, label]
        # Simulate forgetting the original system volume. No Node process
        # may start and no protected plan may be synthesized from SQLite.
        refused = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=60)
        assert refused.returncode and "QL_HANDOFF_CRONTABS" in refused.stderr, refused.stderr
        env["QL_HANDOFF_CRONTABS"] = volumes["/etc/crontabs"]
        outcome = subprocess.run(cmd, env=env, text=True, stdout=subprocess.PIPE, timeout=145)
        cid = outcome.stdout.strip()
        if outcome.returncode:
            raise RuntimeError("Guarded cold handback failed")
        assert re.fullmatch("[a-f0-9]{64}", cid)
        return cid


def launch(ref, *opts, restart=False):
    mounts = ["-v", "/etc/crontabs"]
    if volumes:
        mounts = []
        for dest, name in volumes.items():
            assert not docker("ps", "-q", "--filter", "volume=" + name)
            mounts.extend(["--mount", f"type=volume,src={name},dst={dest}"])
    if restart:
        cid = containers[-1]
        assert container(cid)["Image"] == old == ref
        assert docker("start", cid) == cid
    else:
        cid = handback() if ref == old and volumes else docker("run", "-d", *settings, *mounts, *opts, ref)
        containers.append(cid)
    spec = container(cid)
    assert spec["Image"] == ref
    mounted = {v["Destination"]: v["Name"] for v in spec["Mounts"] if v["Type"] == "volume"}
    assert set(mounted) == {"/ql/data", "/etc/crontabs"}
    assert not volumes or mounted == volumes
    volumes.update(mounted)
    # PM2 can report HTTP health before the entrypoint reaches crond -f.
    # Do not seed the schedule until its single consumer is also ready.
    deadline = time.monotonic() + 62
    seen = []
    while time.monotonic() < deadline:
        state = container(cid)["State"]
        assert state["Running"], state["ExitCode"]
        if state["Health"]["Status"] == "healthy":
            rows = docker("top", cid, "-eo", "pid,stat,comm").splitlines()[1:]
            daemons = [row.split() for row in rows if row.split()[-1] == "crond"]
            if not seen or seen[-1] != daemons:
                seen.append(daemons)
                print("healthy", ref, "crond", daemons, flush=True)
            assert len(daemons) <= 1, (ref, seen)
            if daemons:
                assert not daemons[0][1].startswith("Z"), (ref, seen)
                return cid
        time.sleep(1)
    raise TimeoutError(f"HTTP and crond not ready together for {ref}: {seen}")


# The initial volume is anonymous. Use only the live API to add a managed rule.
common = (Path(__file__).parent / "cases/common.py").read_text()
login = common[:common.index('assert not call("system")')] + common[common.index('token = call('):]
seed = common + r"""
import subprocess
call('scripts', dict(filename='minute.sh', path='', content='#!/bin/bash\ndate +%s >>/ql/data/minutes\n'), 'POST')
call('crons', dict(name='minute', schedule='* * * * *', command='task minute.sh', catchup_seconds=0), 'POST')
plan = Path('/etc/crontabs/root')
for _ in range(200):
    if plan.exists() and 'QL_SYSTEM_DISPATCHED' in plan.read_text():
        break
    time.sleep(.1)
else:
    raise TimeoutError('No system schedule')
external = '# preserved  entry\n* * * * * date +%s >>/ql/data/external\n'
subprocess.run(['crontab', '-'], input=plan.read_text()+external, text=True, check=True)
"""
republish = login + r"""
import subprocess
plan = Path('/etc/crontabs/root')
external = '# preserved  entry\n* * * * * date +%s >>/ql/data/external\n'
assert plan.read_text().count(external) == 1
call('crons', dict(name='new', schedule='0 0 29 2 *', command='task minute.sh', catchup_seconds=0), 'POST')
for _ in range(200):
    current = plan.read_text()
    if current.count('QL_SYSTEM_DISPATCHED') == 2:
        break
    time.sleep(.1)
else:
    raise TimeoutError('Node did not republish the new rule')
assert current.count(external) == 1
assert subprocess.check_output(['crontab', '-l'], text=True) == current
# A concurrent administrator change must not be silently overwritten.
altered = current + '# unexpected local edit\n'
try:
    plan.write_text(altered)
    rejected = subprocess.run(['crontab', str(root/'config/crontab.list')], capture_output=True, text=True)
    assert rejected.returncode and 'unrecognized root crontab' in rejected.stderr
    assert plan.read_text() == altered
finally:
    plan.write_text(current)
subprocess.run(['crontab', str(root/'config/crontab.list')], check=True)
assert plan.read_text() == current
assert db.execute('SELECT installed,pending FROM RustCronProduction WHERE id=1').fetchone() == (current,None)
"""
verify = r"""
import json,sqlite3,sys,time
from pathlib import Path
root = Path('/ql/data')
native = sys.argv[1] in ('native','again')
db = sqlite3.connect('file:/ql/data/db/database.sqlite?mode=ro', uri=True, isolation_level=None)
spool = Path('/etc/crontabs')
plan = (spool/'root').read_text()
assert plan.count('# preserved  entry\n* * * * * date +%s >>/ql/data/external\n') == 1
active = [s for s in plan.splitlines() if not s.lstrip().startswith('#') and 'QL_SYSTEM_DISPATCHED' in s]
assert len(active) == (2 if sys.argv[1] in ('return','restart') else int(not native))
assert ('# Qinglong Rust managed pulse spool' in plan) == native
if sys.argv[1] in ('return','restart'):
    assert db.execute("SELECT phase FROM RustCronTransfer WHERE id=1").fetchone() == ('legacy',)
else:
    assert (root/'config/.rust-scheduler').exists() == native
    assert bool(db.execute("SELECT 1 FROM sqlite_master WHERE name='RustCronFence'").fetchone()) == native
daemons = 0
for f in Path('/proc').glob('[0-9]*/comm'):
    try:
        daemons += f.read_text().strip() == 'crond'
    except FileNotFoundError:
        pass
assert daemons == 1, (sys.argv[1], daemons)
slot = (int(time.time()+3)//60+1)*60
time.sleep(max(0,slot+1-time.time()))
# Observe the two independent effects before looking for the receipt. An
# early reader can contend with the Node writer at the minute boundary.
# Keep the original 16s observation budget, including any SQLite busy time.
deadline = time.monotonic() + 16
db.execute('PRAGMA busy_timeout=0')
minutes, outside, rows = [], [], []
busy = 0
while time.monotonic() < deadline:
    time.sleep(.1)
    if not (root/'minutes').exists() or not (root/'external').exists():
        continue
    minutes = [int(t)//60 for t in (root/'minutes').read_text().split()]
    outside = [int(t)//60 for t in (root/'external').read_text().split()]
    if slot//60 not in minutes or slot//60 not in outside:
        continue
    try:
        db.execute("BEGIN")
        rows = db.execute("SELECT source,state,exit_code,owner FROM CronTriggers WHERE cron_id=(SELECT id FROM Crontabs WHERE name='minute') ORDER BY rowid").fetchall()
    except sqlite3.OperationalError as exc:
        db.rollback()
        if getattr(exc, 'sqlite_errorname', None) != 'SQLITE_BUSY' and str(exc) != 'database is locked':
            raise
        busy += 1
        continue
    if len(rows) == len(minutes) and all(r[:3]==('system','finished',0) for r in rows):
        break
    db.rollback()
else:
    raise TimeoutError((sys.argv[1], slot, minutes, outside, rows, busy))
# Check ownership and integrity against the same completed snapshot.
assert len(rows) == len(set(minutes)) == len(minutes)
assert len(set(outside)) == len(outside) and slot//60 in outside
assert db.execute('PRAGMA integrity_check').fetchall()==[('ok',)]
assert not db.execute('PRAGMA foreign_key_check').fetchall()
db.close()
owner = rows[-1][3]
assert (owner == 'rust-timer') if native else owner.startswith('crond:')
if native:
    assert any(int(p.stat().st_mtime)//60 == slot//60 for p in spool.glob('.pulse-*'))
print(json.dumps(dict(slot=slot, managed=minutes, external=outside, native=native, busy=busy)))
"""
try:
    for mode, image, flag in [
        ("seed", old, []),
        ("native", pair["image"], ["-e", "QL_RUST_NODE_TAKEOVER=offline"]),
        ("return", old, []),
        ("restart", old, []),
        ("again", pair["image"], ["-e", "QL_RUST_NODE_TAKEOVER=offline"]),
    ]:
        cid = launch(image, *flag, restart=mode == "restart")
        if mode == "seed":
            docker("exec", cid, "python3", "-I", "-c", seed, mode)
        if mode == "return":
            docker("exec", cid, "python3", "-I", "-c", republish, mode)
        if mode == "restart":
            docker("exec", cid, "/usr/local/bin/crontab", "--published")
        result = json.loads(docker("exec", cid, "python3", "-I", "-c", verify, mode))
        assert all(p["slot"]//60 in result["managed"] for p in results)
        assert all(p["slot"]//60 in result["external"] for p in results)
        print(mode, result, flush=True)
        results.append(result)
        docker("kill", "--signal=KILL", cid)
        assert not container(cid)["State"]["Running"]
finally:
    # Also collect a failed handback that created the named container
    # before readiness failed. Verify its unique environment and mounts.
    stranded = docker("ps", "-aq", "--no-trunc", "--filter", "name=^/" + label + "$")
    if stranded and stranded not in containers:
        spec = container(stranded)
        assert {m["Name"] for m in spec["Mounts"] if m["Type"]=="volume"} == set(volumes.values())
        containers.append(stranded)
    for cid in reversed(containers):
        container(cid)
        docker("rm", "-fv", cid)
assert not set(volumes.values()).intersection(docker("volume", "ls", "-q").splitlines())
(proof / "crond.json").write_text(json.dumps(results, indent=2) + "\n")
