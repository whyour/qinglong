"""Exercise a cold handback to a pre-ledger Node image. No host data or network."""
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import tempfile
import time

if not __debug__:
    raise SystemExit("Enable assertions")
old, rust, mode = sys.argv[1:]
assert mode in ("node", "system") and old != rust
assert all(re.fullmatch(r"sha256:[a-f0-9]{64}", v) for v in (old, rust))
here = Path(__file__).resolve().parent
label = "ql-small-" + secrets.token_hex(16)
volume = label + "-data"
name = label + "-old"
common = (here / "cases/common.py").read_text()
login = common[:common.index('assert not call("system")')] + common[common.index('token = call('):]
containers = []
options = ["--network=none", "--cpus=1", "--memory=1g", "--memory-swap=1g", "--pull=never"]
mount = ["-v", volume + ":/ql/data"]
cli = ["docker", "run", "--rm", *options, *mount, "--entrypoint", "/ql/bin/qinglong-runtime-shadow",
       "-e", "QL_RUST_NODE_TAKEOVER=offline", rust, "--interrupted", "/ql/data/db/database.sqlite"]


def docker(*args, script=None):
    return subprocess.check_output(["docker", *args], text=True, input=script, timeout=95).strip()


def inspect(cid):
    info, = json.loads(docker("inspect", cid))
    assert cid == info["Id"] and info["HostConfig"]["NetworkMode"] == "none"
    assert "QL_ACCEPTANCE=" + label in info["Config"]["Env"]
    assert any(m.get("Name") == volume and m["Destination"] == "/ql/data" for m in info["Mounts"])
    return info


def ready(cid, img):
    containers.append(cid)
    for _ in range(90):
        info = inspect(cid)
        state = info["State"]
        assert info["Image"] == img and state["Running"] and not state["OOMKilled"]
        if state["Health"]["Status"] == "healthy":
            return cid
        time.sleep(1)
    raise TimeoutError("health")


def panel(img):
    assert not docker("ps", "-q", "--filter", "volume=" + volume)
    cid = docker("run", "-d", *options, *mount, "--env-file", envfile,
                 *(["-e", "QL_RUST_NODE_TAKEOVER=offline"] if img == rust else []), img)
    return ready(cid, img)


def guest(cid, body):
    return docker("exec", "-i", cid, "python3", "-I", "-", mode, script=body)


def switch():
    return subprocess.run(["bash", here.parent / "tools/legacy-handoff.sh", rust, old, volume, envfile, name],
                          env={**os.environ, "QL_HANDOFF_NETWORK": "none", "QL_HANDOFF_CPUS": "1",
                               "QL_HANDOFF_MEMORY": "1g", "QL_HANDOFF_PUBLISH": ""},
                          stdout=subprocess.PIPE, text=True, timeout=120)


work = r"""
call("system/config/cron-concurrency", {"cronConcurrency":1}, "PUT")
for task in ("hold","waiting"):
    content = "#!/bin/bash\necho "+task+"-start >> /ql/data/marks\n"
    content += "sleep 90\n" if task == "hold" else "sleep 1\n"
    content += "echo "+task+"-end >> /ql/data/marks\n"
    call("scripts",dict(filename=task+".sh", path="", content=content),"POST")
    call("crons",dict(name=task, command="task "+task+".sh", schedule="0 0 29 2 *"), "POST")
    ident, = db.execute("SELECT id FROM Crontabs WHERE name=?", [task]).fetchone()
    call("crons/run",[ident],"PUT")
    for _ in range(150):
        if (root/"marks").exists() and db.execute("SELECT state FROM CronTriggers WHERE cron_id=?",[ident]).fetchone()==(("running",) if task=="hold" else ("queued",)):
            break
        time.sleep(.1)
    else:
        raise TimeoutError(task)
print(json.dumps(db.execute("SELECT id FROM CronTriggers ORDER BY rowid").fetchall()))
"""
check = r"""
assert db.execute("pragma integrity_check").fetchone()==("ok",)
assert not db.execute("pragma foreign_key_check").fetchall()
for table in ["CronConcurrencyWaiters","CronConcurrencyLeases"]:
    assert db.execute("SELECT count(*) FROM "+table).fetchone()==(0,)
print(json.dumps(dict(rows=db.execute("SELECT id,state,reason,exit_code,counted FROM CronTriggers ORDER BY rowid").fetchall(),
    marks=(root/"marks").read_text().splitlines(),phase=db.execute("select phase from RustCronTransfer").fetchone()[0])))
"""
assert volume not in docker("volume", "ls", "-q").splitlines()
assert docker("volume", "create", "--label", "ql.check="+label, volume) == volume
try:
    with tempfile.TemporaryDirectory() as temp:
        envfile = Path(temp) / "panel.env"
        envfile.write_text(f"QL_ACCEPTANCE={label}\nQL_SCHEDULER={mode}\nTZ=UTC\n"
                           f"JWT_SECRET={secrets.token_hex(32)}\nQL_TEST_PASS={secrets.token_hex(16)}Ab1\n")
        src = panel(old)
        guest(src, common)
        docker("stop", "-t", "12", src)
        source = panel(rust)
        assert switch().returncode != 0 and inspect(source)["State"]["Running"]
        hold, waiting = json.loads(guest(source, login + "\nimport time\n" + work))
        docker("kill", source)
        transfer = switch()
        if transfer.returncode and re.fullmatch(r"[0-9a-f]{64}", transfer.stdout.strip()):
            containers.append(transfer.stdout.strip())
        assert transfer.returncode == 0
        target = ready(transfer.stdout.strip(), old)
        after = json.loads(guest(target, login + check))
        print(json.dumps({"original":old, "rust":rust, "scheduler":mode, "legacy":after}), flush=True)
        # The drain parks Rust. Starting the legacy scheduler then claims ownership.
        assert after == dict(rows=[[hold[0],"unknown","restart",None,0],[waiting[0],"finished",None,0,1]],
                             marks=["hold-start","waiting-start","waiting-end"],phase="legacy"), after
        docker("stop", "-t", "12", target)
        resumed = panel(rust)
        time.sleep(3)
        later = json.loads(guest(resumed, login + check))
        assert later == dict(after, phase="active")
        docker("stop", "-t", "15", resumed)
        unresolved, = json.loads(subprocess.check_output(cli, text=True, timeout=20))
        assert unresolved["trigger"] == hold[0]
        print(json.dumps({"resumed":later, "unresolved":unresolved}), flush=True)
finally:
    for cid in reversed(containers):
        inspect(cid)
        docker("rm", "-fv", cid)
    assert docker("volume", "inspect", "--format", '{{index .Labels "ql.check"}}', volume) == label
    docker("volume", "rm", volume)
