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
original, native, scheduler, *options = sys.argv[1:]
drain = "--drain" in options
pulse = options[:1] in (["--late-pulse"], ["--missing-pulse"])
if pulse:
    assert scheduler == "system" and options[1:] in ([], ["--drain"])
else:
    assert options in ([], ["--direct"], ["--backlog"], ["--overlap"], ["--drain"])
overlap = options == ["--overlap"]
backlog = pulse or overlap or options in (["--backlog"], ["--drain"])
direct = bool(options)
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



def competing_start(primary, image, queued):
    # Exercise the unmodified entrypoint. An unhealthy Node may still serve
    # HTTP and take work, so inspect the original IDs and real budget as well.
    assert volume and primary in containers
    assert inspect(primary)["State"]["Running"]
    assert docker("ps", "--no-trunc", "-q", "--filter", "volume=" + volume) == primary
    rival = docker("create", *env, "-v", volume + ":/ql/data", image)
    containers.append(rival)
    spec = inspect(rival)
    assert spec["Image"] == image and spec["HostConfig"]["NetworkMode"] == "none"
    mount, = spec["Mounts"]
    assert mount["Name"] == volume and mount["Destination"] == "/ql/data"
    docker("start", rival)
    for _ in range(40):
        state = inspect(rival)["State"]
        assert not state["OOMKilled"] and state["Health"]["Status"] != "healthy"
        if not state["Running"]:
            assert state["ExitCode"] != 0
            break
        time.sleep(1)
    if image == native:
        assert not state["Running"] and state["ExitCode"] == 1
    elif state["Running"]:
        docker("exec", "-i", rival, "python3", "-I", "-", script="""
import socket
with socket.socket() as s:
    s.settimeout(2)
    assert s.connect_ex(('127.0.0.1', 5700)) != 0
""")
        docker("kill", rival)
    assert not inspect(rival)["State"]["Running"]
    assert inspect(primary)["State"]["Health"]["Status"] == "healthy"
    if queued:
        docker("exec", "-i", primary, "python3", "-I", "-", *(row[0] for row in queued), script="""
import sqlite3, sys
db = sqlite3.connect('file:/ql/data/db/database.sqlite?mode=ro', uri=True)
assert db.execute('SELECT phase FROM RustCronTransfer').fetchone() == ('active',)
assert db.execute('SELECT count(*) FROM CronConcurrencyLeases').fetchone() == (1,)
for ident in sys.argv[1:]:
    assert db.execute('SELECT state, started_at FROM CronTriggers WHERE id=?', (ident,)).fetchone() == ('queued', None)
    assert db.execute('SELECT count(*) FROM CronConcurrencyWaiters WHERE trigger_id=?', (ident,)).fetchone() == (1,)
""")

common = (Path(__file__).parent / "cases/common.py").read_text()
login = common[:common.index("assert not call(\"system\")")] + common[common.index("token = call("):]
probe = r"""
import subprocess
system = sys.argv[2] == 'system'
backlog = sys.argv[3:4] in (['--backlog'], ['--overlap'], ['--drain'], ['--late-pulse'], ['--missing-pulse'])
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
    # A newly published managed plan must remain eligible for Rust re-entry.
    call('scripts', dict(filename='changed.sh', path='', content='#!/bin/bash\nexit 0\n'), 'POST')
    call('crons', dict(name='changed', schedule='0 0 29 2 *', command='task changed.sh'), 'POST')
if mode == 'again':
    added = db.execute("SELECT id FROM Crontabs WHERE name='changed'").fetchall()
    assert len(added) == 1 and call('crons/' + str(added[0][0]))['command'] == 'task changed.sh'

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
    if not rust:
        assert res['phase'] == 'legacy', res
if backlog and mode == 'first':
    # Drain tests free two permits simultaneously. The two accepted slots
    # of the same single-instance task must still run serially.
    permits = 2 if sys.argv[3:] == ['--drain'] else 1
    call('system/config/cron-concurrency', {'cronConcurrency': permits}, 'PUT')
    assert call('system/config')['effectiveCronConcurrency'] == permits
    call('scripts', dict(filename='busy.sh', path='', content='#!/bin/bash\necho started >>/ql/data/busy\nsleep 190\n'), 'POST')
    call('crons', dict(name='busy', command='task busy.sh', schedule='0 0 29 2 *'), 'POST')
    if permits == 2:
        call('crons', dict(name='busy2', command='task busy.sh', schedule='0 0 29 2 *'), 'POST')
    busy = [v[0] for v in db.execute("SELECT id FROM Crontabs WHERE name IN ('busy','busy2')")]
    assert len(busy) == permits
    target = (int(time.time()+8)//60+1)*60
    time.sleep(max(0, target-7-time.time()))
    call('crons/run', busy, 'PUT')
    for _ in range(75):
        if (root/'busy').exists() and len((root/'busy').read_text().splitlines()) == permits:
            break
        time.sleep(.05)
    assert (root/'busy').read_text().splitlines() == ['started'] * permits
    # Hold only this isolated BusyBox daemon across the first boundary.
    # No writes to either the pulse files or the trigger ledger.
    fault = sys.argv[3:4]
    if fault in (['--late-pulse'], ['--missing-pulse']):
        import signal
        assert system and os.getpid() != 1 and time.time() < target
        daemon, = [int(f.parent.name) for f in Path('/proc').glob('[0-9]*/comm')
                   if f.exists() and f.read_text().strip() == 'crond']
        assert daemon > 1
        os.kill(daemon, signal.SIGSTOP)
        try:
            release = target + (1.5 if fault == ['--late-pulse'] else 4)
            time.sleep(max(0, release-time.time()))
        finally:
            os.kill(daemon, signal.SIGCONT)
    def snapshot():
        return dict(at=time.time(), slots=db.execute(
            "SELECT scheduled_at,source,state,reason,queued_at,started_at FROM CronTriggers WHERE cron_id=? ORDER BY scheduled_at",
            (ident,)).fetchall(), cursor=db.execute(
            "SELECT next_at FROM RustCronCursors WHERE cron_id=?", (ident,)).fetchall(),
            pulses=[p.stat().st_mtime for p in Path('/etc/crontabs').glob('.pulse-*')])
    time.sleep(max(0, target+6-time.time()))
    first = snapshot()
    time.sleep(max(0, target+66-time.time()))
    pending = db.execute("SELECT id,scheduled_at FROM CronTriggers WHERE cron_id=? AND state='queued' AND started_at IS NULL ORDER BY scheduled_at", (ident,)).fetchall()
    res['observations'] = [first, snapshot()]
    print(json.dumps(res['observations']), file=sys.stderr, flush=True)
    assert [s for _, s in pending] == [target*1000,(target+60)*1000], pending
    if fault in (['--late-pulse'], ['--missing-pulse']):
        admitted, = [row for row in first['slots'] if row[0] == target*1000]
        assert admitted[2] == 'queued' and admitted[4] >= (target+1)*1000, admitted
        if fault == ['--missing-pulse']:
            assert admitted[1] == 'recovery' and admitted[4] < (target+4)*1000
        else:
            assert admitted[1] == 'system' and admitted[4] < (target+2.5)*1000
    res['queued'] = pending
if backlog and mode in ('return', 'again'):
    permits = 2 if sys.argv[3:] == ['--drain'] else 1
    assert (root/'busy').read_text().splitlines() == ['started'] * permits
    assert db.execute("SELECT t.state,t.reason FROM CronTriggers t JOIN Crontabs c ON t.cron_id=c.id WHERE c.name IN ('busy','busy2')").fetchall() == [('unknown','restart')] * permits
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
        raise AssertionError((mode, slot, minutes, rows, db.execute(
            'SELECT id,reason,scheduled_at,queued_at,started_at,finished_at FROM CronTriggers WHERE cron_id=? ORDER BY rowid',
            (ident,)).fetchall()))
    # Different slots may legitimately drain in the same wall minute.
    assert len(rows) == len(minutes), (rows, minutes)
    if backlog:
        planned = db.execute('SELECT id,coalesce(scheduled_at,system_dispatch_at,observed_at)/60000 FROM CronTriggers WHERE cron_id=? ORDER BY rowid', (ident,)).fetchall()
        assert len(planned) == len(set(m for _, m in planned)) == len(rows), planned
        assert slot//60 in [m for _, m in planned], planned
        res['planned'] = planned
    else:
        assert len(rows) == len(set(minutes)), (rows, minutes)
    if system:
        assert rows[-1][0] == 'system', (mode, slot, minutes, rows)
        assert rows[-1][3] == 'rust-timer' if rust else rows[-1][3].startswith('crond:')
    res.update(slot=slot//60, minutes=minutes, source=rows[-1][0], receipts=len(rows))
assert db.execute('PRAGMA integrity_check').fetchall() == [('ok',)]
assert not db.execute('PRAGMA foreign_key_check').fetchall()
res['schema'] = {t:[r[1] for r in db.execute('SELECT * FROM pragma_table_info(?)',(t,))] for t, in
                 db.execute("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")}
print(json.dumps(res))
"""
try:
    modes = ["seed", "first", "return", "again"]
    if not direct:
        modes.insert(2, "recovery")
    for mode in modes:
        if mode == "return" and drain:
            assert not docker("ps", "-q", "--filter", "volume=" + volume)
            # Drain the exact admitted IDs before the historical scheduler
            # can race both single-instance submissions against one another.
            docker("run", "--rm", *env, "-v", volume + ":/ql/data",
                   "-e", "QL_RUST_LEGACY_DRAIN=1", "-e", "QL_RUST_NODE_TAKEOVER=offline", native)
            proof = docker("run", "--rm", *env, "-v", volume + ":/ql/data:ro",
                           "--entrypoint", "python3", native, "-I", "-c", """
import json,sqlite3
db = sqlite3.connect('file:/ql/data/db/database.sqlite?mode=ro', uri=True)
assert db.execute("SELECT phase FROM RustCronTransfer").fetchall() == [('parked',)]
print(json.dumps(db.execute("SELECT id,scheduled_at,started_at,finished_at,state,counted FROM CronTriggers WHERE owner='rust-timer' AND scheduled_at IS NOT NULL ORDER BY scheduled_at").fetchall()))
""")
            slots = {row[0] for row in steps[1]["queued"]}
            drained = [r for r in json.loads(proof) if r[0] in slots]
            assert [r[:2] for r in drained] == steps[1]["queued"], proof
            assert all(r[4:] == ["finished", 1] for r in drained), proof
            assert drained[0][2] <= drained[0][3] <= drained[1][2] <= drained[1][3], proof
            print("drained", proof, file=sys.stderr, flush=True)
        cid, volume = start(original if mode in ("seed", "return") else native)
        source = common if mode == "seed" else login
        result = json.loads(docker("exec", "-i", cid, "python3", "-I", "-", mode, scheduler, *options, script=source + "\n" + probe))
        if backlog and mode in ("return", "again"):
            for trigger, at in steps[1]["queued"]:
                assert [trigger, at // 60000] in result["planned"], result
        if overlap and mode in ("seed", "first"):
            competing_start(cid, native if mode == "seed" else original, result.get("queued"))
            result["competingStartBlocked"] = True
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
        if mode == "first":
            assert state["ExitCode"] == 137, state["ExitCode"]
        steps.append(result)
        print(json.dumps(result), file=sys.stderr, flush=True)
finally:
    for cid in reversed(containers):
        inspect(cid)
        docker("rm", "-fv", cid)
assert volume not in docker("volume", "ls", "-q").splitlines()
print(json.dumps(dict(original=original, native=native, scheduler=scheduler, direct=direct and not drain, drained=drain, backlog=backlog, overlap=overlap, steps=steps, cleaned=True)))
