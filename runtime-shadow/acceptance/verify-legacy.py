"""Swap an untouched develop image and a standalone Rust image on one disposable volume."""
import json
from pathlib import Path
import re
import secrets
import subprocess
import sys
import time

if not __debug__:
    raise SystemExit("Run with Python assertions enabled")
original, native, scheduler = sys.argv[1:]
assert scheduler in ("system", "node") and original != native
assert all(re.fullmatch(r"sha256:[a-f0-9]{64}", i) for i in (original, native))
label = "ql-small-" + secrets.token_hex(16)
env = ["--network=none", "--pull=never", "--cpus=1", "--memory=1g", "--memory-swap=1g",
       "--label", "ql.check=" + label, "-e", "QL_ACCEPTANCE=" + label, "-e", "TZ=UTC",
       "-e", "QL_SCHEDULER=" + scheduler, "-e", "QL_TEST_PASS=" + secrets.token_hex(16) + "Ab1",
       "-e", "JWT_SECRET=" + secrets.token_hex(32)]
containers = []
volume = None
steps = []


def docker(*args, script=None):
    return subprocess.check_output(["docker", *args], text=True, input=script, timeout=155).strip()


def inspect(cid):
    info, = json.loads(docker("container", "inspect", cid))
    assert info["Id"] == cid and info["Config"]["Labels"]["ql.check"] == label
    return info


def start(image):
    mounts = ["-v", "/ql/data"]
    if volume:
        assert not docker("ps", "-q", "--filter", "volume=" + volume)
        mounts = ["-v", volume + ":/ql/data"]
    if image == native:
        mounts.extend(["-e", "QL_RUST_NODE_TAKEOVER=offline"])
    cid = docker("create", *env, *mounts, image)
    containers.append(cid)
    spec = inspect(cid)
    assert spec["Image"] == image
    mount, = spec["Mounts"]
    assert mount["Destination"] == "/ql/data" and mount["Type"] == "volume"
    assert not volume or mount["Name"] == volume
    docker("start", cid)
    for _ in range(75):
        state = inspect(cid)["State"]
        assert state["Running"], (cid, state["ExitCode"])
        if state["Health"]["Status"] == "healthy":
            return cid, mount["Name"]
        time.sleep(1)
    raise TimeoutError("Panel not healthy")


common = (Path(__file__).parent / "cases/common.py").read_text()
login = common[:common.index("assert not call(\"system\")")] + common[common.index("token = call("):]
probe = r"""
import subprocess
system = sys.argv[2] == 'system'
rust = mode in ('first', 'recovery', 'again')
if mode == 'seed':
    assert not Path('/ql/bin/qinglong-runtime-shadow').exists()
    call('envs', [dict(name='LEGACY_VALUE', value='original')], 'POST')
    call('scripts', dict(filename='minute.sh', path='', content='#!/bin/bash\ndate +%s >>/ql/data/minutes\n'), 'POST')
    call('crons', dict(name='minute', schedule='* * * * *', command='task minute.sh', catchup_seconds=0), 'POST')
if mode == 'first':
    call('envs', [dict(name='RUST_VALUE', value='new')], 'POST')
    if not system:
        line = b'2 1 1 1 * echo imported\n'
        def upload():
            subprocess.run(['crontab', '-'], input=line * 2, check=True)
            call('crons/import')
        upload()
        query = "SELECT * FROM Crontabs WHERE command='echo imported'"
        ident, = db.execute("SELECT id FROM Crontabs WHERE command='echo imported'").fetchall()
        call('crons/disable', list(ident), 'PUT')
        saved, = db.execute(query).fetchall()
        time.sleep(1)
        upload()
        assert db.execute(query).fetchall() == [saved]
        res['duplicateImports'] = 1
        subprocess.run(['crontab', '-'], input=b'', check=True)
if mode == 'return':
    assert not Path('/ql/bin/qinglong-runtime-shadow').exists()
    call('envs', [dict(name='BACK_VALUE', value='returned')], 'POST')
count = 1 if mode == 'seed' else 3 if mode in ('return', 'again') else 2
for key, expected in [('LEGACY_VALUE','original'), ('RUST_VALUE','new'), ('BACK_VALUE','returned')][:count]:
    ident, = db.execute('SELECT id FROM Envs WHERE name=?', (key,)).fetchall()
    assert call('envs/' + str(ident[0]))['value'] == expected
res['envs'] = count
ident, = db.execute("SELECT id FROM Crontabs WHERE name='minute'").fetchone()
assert call('crons/' + str(ident))['command'] == 'task minute.sh'
def phase():
    return db.execute('SELECT phase FROM RustCronTransfer WHERE id=1').fetchone()[0]
if mode != 'seed':
    res['phase'] = phase()
    if rust:
        assert res['phase'] == 'active', res
    if system and not rust:
        assert res['phase'] == 'legacy', res
if mode != 'first':
    slot = (int(time.time()+4)//60+1)*60
    time.sleep(max(0, slot+1-time.time()))
    for _ in range(185):
        rows = db.execute('SELECT source,state,exit_code,owner FROM CronTriggers WHERE cron_id=? ORDER BY rowid', (ident,)).fetchall()
        minutes = [int(v)//60 for v in (root/'minutes').read_text().split()] if (root/'minutes').exists() else []
        if slot//60 in minutes and rows and all(r[1:3] == ('finished',0) for r in rows):
            break
        time.sleep(.1)
    else:
        raise AssertionError((mode, slot, minutes, rows))
    assert len(rows) == len(set(minutes)) == len(minutes), (rows, minutes)
    if system:
        assert rows[-1][0] == 'system'
        assert rows[-1][3] == 'rust-timer' if rust else rows[-1][3].startswith('crond:')
    res.update(slot=slot//60, minutes=minutes, source=rows[-1][0], receipts=len(rows))
assert db.execute('PRAGMA integrity_check').fetchall() == [('ok',)]
assert not db.execute('PRAGMA foreign_key_check').fetchall()
res['schema'] = {t:[r[1] for r in db.execute('SELECT * FROM pragma_table_info(?)',(t,))] for t, in
                 db.execute("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")}
print(json.dumps(res))
"""
try:
    for mode in ("seed", "first", "recovery", "return", "again"):
        cid, volume = start(original if mode in ("seed", "return") else native)
        source = common if mode == "seed" else login
        result = json.loads(docker("exec", "-i", cid, "python3", "-I", "-", mode, scheduler, script=source + "\n" + probe))
        schema = result.pop("schema")
        if not steps:
            baseline = schema
        assert all(set(cols) <= set(schema[t]) for t, cols in baseline.items())
        result.update(mode=mode, tables=len(schema), added=sorted(schema.keys() - baseline.keys()))
        if "minutes" in result:
            assert all(p["slot"] in result["minutes"] for p in steps if "slot" in p)
        if mode == "first":
            docker("kill", "--signal=KILL", cid)
        else:
            docker("stop", "--time", "15", cid)
        state = inspect(cid)["State"]
        assert not state["Running"] and not state["OOMKilled"]
        result["exit"] = state["ExitCode"]
        if mode in ("recovery", "again"):
            assert state["ExitCode"] == 0, state["ExitCode"]
        steps.append(result)
        print(json.dumps(result), file=sys.stderr, flush=True)
finally:
    for cid in reversed(containers):
        inspect(cid)
        docker("rm", "-fv", cid)
assert volume not in docker("volume", "ls", "-q").splitlines()
print(json.dumps(dict(original=original, native=native, scheduler=scheduler, steps=steps, cleaned=True)))
