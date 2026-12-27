"""Run only on a Docker test host with the original Node and candidate image IDs."""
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
    raise SystemExit("Enable Python assertions")
node, rust = sys.argv[1:]
assert node != rust and all(re.fullmatch("sha256:[0-9a-f]{64}", s) for s in (node, rust))
here = Path(__file__).resolve().parent
label = "ql-small-" + secrets.token_hex(16)
volume = label + "-subscriptions"
name = label + "-legacy"
owned = []
common = (here / "cases/common.py").read_text()
login = common[:common.index('assert not call("system")')] + common[common.index('token = call('):]
case = (here / "cases/subscription_recovery.py").read_text()
bounds = ["--pull=never", "--network=none", "--cpus=1", "--memory=1g", "--memory-swap=1g"]
mount = ["--mount", "type=volume,src=" + volume + ",dst=/ql/data,volume-nocopy"]


def docker(*args, script=None):
    return subprocess.check_output(["docker", *args], input=script, text=True, timeout=155).strip()


def check(cid):
    info, = json.loads(docker("inspect", cid))
    assert cid == info["Id"] and info["HostConfig"]["NetworkMode"] == "none"
    assert "QL_ACCEPTANCE=" + label in info["Config"]["Env"]
    assert any(m.get("Name") == volume and m["Destination"] == "/ql/data" for m in info["Mounts"])
    return info


def start(image, cid=None):
    if not cid:
        assert not docker("ps", "-q", "--filter", "volume=" + volume)
        args = ["-e", "QL_RUST_NODE_TAKEOVER=offline"] if image == rust else []
        cid = docker("run", "-d", *bounds, *mount, "--env-file", envfile, *args, image)
    owned.append(cid)
    for _ in range(90):
        info = check(cid)
        state = info["State"]
        assert info["Image"] == image and state["Running"] and not state["OOMKilled"]
        if state["Health"]["Status"] == "healthy":
            return cid
        time.sleep(1)
    raise TimeoutError("unhealthy panel")


def stage(cid, mode):
    check(cid)
    body = (common if mode == "seed" else login) + "\n" + case
    print(mode, docker("exec", "-i", cid, "python3", "-I", "-", mode, script=body), flush=True)


def crash(cid):
    check(cid)
    docker("kill", "--signal=KILL", cid)
    assert docker("wait", cid) == "137" and not check(cid)["State"]["OOMKilled"]


def handoff(allow):
    result = subprocess.run(
        ["bash", here.parent / "tools/legacy-handoff.sh", rust, node, volume, envfile, name],
        env={**os.environ, "QL_HANDOFF_NETWORK": "none", "QL_HANDOFF_MEMORY": "1g",
             "QL_HANDOFF_CPUS": "1", "QL_HANDOFF_PUBLISH": "", "QL_HANDOFF_CRONTABS": ""},
        text=True, capture_output=True, timeout=180,
    )
    cid = result.stdout.strip()
    if not allow:
        assert result.returncode and "incomplete transfer" in result.stderr, result.stderr[-250:]
        assert not docker("ps", "-q", "--filter", "volume=" + volume)
        return
    assert not result.returncode, result.stderr[-250:]
    return start(node, cid)


assert not docker("volume", "ls", "-q", "--filter", "name=" + volume)
assert docker("volume", "create", "--label", "ql.check=" + label, volume) == volume
try:
    with tempfile.TemporaryDirectory() as tmp:
        envfile = Path(tmp) / "panel.env"
        envfile.write_text(f"QL_ACCEPTANCE={label}\nQL_SCHEDULER=node\nTZ=UTC\n"
                           f"JWT_SECRET={secrets.token_hex(32)}\nQL_TEST_PASS={secrets.token_hex(16)}Ab1\n")
        old = start(node)
        stage(old, "seed")
        crash(old)
        first = start(rust)
        stage(first, "adopt")
        crash(first)
        # Unclean SQLite exit with an open write transaction on this synthetic volume.
        # This tests journal recovery, not loss of the host's disk or write cache.
        assert not docker("ps", "-q", "--filter", "volume=" + volume)
        docker("run", "--rm", "-i", *bounds, *mount, "--entrypoint", "python3", rust,
               "-I", "-", script="""
import os, sqlite3
db=sqlite3.connect('/ql/data/db/database.sqlite')
db.execute('PRAGMA cache_size=1')
db.execute('BEGIN IMMEDIATE')
assert db.execute('DELETE FROM RustSubscriptionQueue WHERE started=1').rowcount == 1
db.execute('UPDATE Subscriptions SET status=1')
db.execute('CREATE TABLE test_power_loss(x)')
db.execute('INSERT INTO test_power_loss VALUES(zeroblob(1048576))')
os._exit(0)
""")
        second = start(rust)
        stage(second, "quarantine")
        docker("stop", "-t", "15", second)
        handoff(False)
        third = start(rust)
        stage(third, "resume")
        docker("stop", "-t", "15", third)
        legacy = handoff(True)
        stage(legacy, "legacy")
        docker("stop", "-t", "15", legacy)
        final = start(rust)
        stage(final, "return")
        docker("stop", "-t", "15", final)
finally:
    legacy_id = docker("ps", "-aq", "--no-trunc", "--filter", "name=^/" + name + "$")
    if legacy_id and legacy_id not in owned:
        owned.append(legacy_id)
    for cid in reversed(owned):
        check(cid)
        docker("rm", "-fv", cid)
    assert docker("volume", "inspect", "--format", '{{index .Labels "ql.check"}}', volume) == label
    docker("volume", "rm", volume)
