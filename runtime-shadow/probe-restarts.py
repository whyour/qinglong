#!/usr/bin/env python3
"""Host-side cold restart probe for standalone-bundle, with no client in the panel cgroup."""
from datetime import datetime
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import time

cid, volume, count = sys.argv[1:]
root = Path(volume).resolve()
assert __debug__ and root.parent == Path(os.environ['QL_DEV_FIXTURE']) == Path.cwd()
assert str(root).startswith(('/tmp/ql-native.', '/tmp/ql-rustpanel.')) and root.name.startswith('test')
assert 1 <= int(count) <= 100 and len(cid) == 64 and cid.isalnum()
log = Path('restarts.json')
records = []
database = (root / 'data/db/database.sqlite').as_uri() + '?mode=ro'


def read_slot():
    db = sqlite3.connect(database, uri=True, timeout=2)
    try:
        return db.execute('SELECT scheduled_at, state, command_started_at, queued_at FROM CronTriggers '
                          'WHERE scheduled_at IS NOT NULL ORDER BY scheduled_at DESC LIMIT 1').fetchone()
    finally:
        db.close()


def stamp():
    return time.time_ns() // 1000000


def epoch(iso):
    return int(datetime.fromisoformat(iso.replace('Z', '+00:00')).timestamp() * 1000)


for index in range(int(count)):
    latest = read_slot()
    assert latest[1] == 'finished'
    expected = latest[0] + 6000
    # Stop just before a due slot. Leave enough time for /driver.py to
    # verify and settle all previous work before the next controlled stop.
    gap = expected - 200 - stamp()
    assert gap > 0, 'missed the restart window'
    time.sleep(gap / 1000)
    before = stamp()
    subprocess.run(['docker', 'restart', '-t', '18', cid], check=True, stdout=subprocess.DEVNULL)
    returned = stamp()
    started = subprocess.check_output(['docker', 'inspect', '-f', '{{.State.StartedAt}}', cid], text=True).strip()
    deadline = time.monotonic() + 35
    while time.monotonic() < deadline:
        slot, state, command, queued = read_slot()
        if slot >= expected and state == 'finished':
            break
        time.sleep(.05)
    else:
        raise RuntimeError('scheduler failed to settle after cold restart')
    assert slot == expected and command and queued
    # A slow container stop can let the outgoing process finish this slot.
    # Independently require the new listener; never reuse the previous log.
    while time.monotonic() < deadline:
        output = subprocess.check_output(['docker', 'logs', '--timestamps', '--since', started, cid],
                                         stderr=subprocess.STDOUT, text=True)
        bound = next((epoch(line.split()[0]) for line in output.splitlines()
                      if line.endswith(' 127.0.0.1:5700')), None)
        if bound is not None:
            break
        time.sleep(.05)
    else:
        raise TimeoutError('no new listening socket after restart')
    entry = next((epoch(line.split()[0]) for line in output.splitlines() if '检测配置文件' in line), None)
    events = subprocess.check_output(['docker', 'exec', cid, 'cat', '/sys/fs/cgroup/memory.events'], text=True)
    assert all(key + ' 0' in events.splitlines() for key in ('oom', 'oom_kill'))
    result = dict(request=before, container=epoch(started), returned=returned, entry=entry, listener=bound,
                  scheduled=slot, queued=queued, command=command, outgoing=command < epoch(started))
    records.append(result)
    log.write_text(json.dumps(records) + '\n')
    print('Cold restart', index + 1, 'request to container, listener, slot to command (ms)',
          epoch(started) - before, bound - before, command - slot, flush=True)
