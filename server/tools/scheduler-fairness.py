#!/usr/bin/env python3
"""Exercise delayed admission and live overlap in a fresh standalone dev fixture."""
from collections import Counter
import json
import os
from pathlib import Path
import sqlite3
import time
from urllib.request import Request, urlopen

data = Path('/ql/data')
assert __debug__ and Path('/.dockerenv').exists() and os.environ['QL_TEST_NATIVE_ONLY'] == 'absent'
assert os.environ['QL_RUST_CRON_HANDOFF'] == 'standalone'
token = (data / 'session').read_text()
db = sqlite3.connect((data / 'db/database.sqlite').as_uri() + '?mode=ro', uri=True, timeout=5)
assert db.execute('SELECT COUNT(*) FROM Crontabs').fetchone() == (0,)


def api(route, body, method='POST'):
    req = Request('http://127.0.0.1:5700/panel/api/' + route, method=method,
                  headers={'Content-Type': 'application/json', 'Authorization': 'Bearer ' + token},
                  data=json.dumps(body).encode())
    with urlopen(req, timeout=10) as response:
        result = json.load(response)
        assert result['code'] == 200, (route, result['code'])
        return result.get('data')


def until(predicate, seconds=15):
    deadline = time.monotonic() + seconds
    while not predicate():
        if time.monotonic() > deadline:
            raise TimeoutError('scheduler fixture did not reach expected state')
        time.sleep(.04)


def plan(name, seconds, instants, **options):
    rule = ','.join(str(i % 60) for i in sorted(instants)) + ' * * * * *'
    args = dict(name=name, command=f'bash /ql/data/scripts/check.sh {name} {seconds}', schedule=rule)
    return api('crons', {**args, **options})['id']


def rows(first, last):
    return db.execute('SELECT cron_id,scheduled_at/1000,state,reason,started_at,finished_at,id '
                      'FROM CronTriggers WHERE scheduled_at BETWEEN ? AND ? ORDER BY scheduled_at,cron_id',
                      (first * 1000, last * 1000)).fetchall()


def settled(first, last, count):
    items = rows(first, last)
    return len(items) == count and all(r[2] in ('finished', 'skipped') for r in items)


def witnesses(items):
    starts = Counter((data / 'test-starts').read_text().splitlines())
    ends = Counter((data / 'test-ends').read_text().splitlines())
    assert len(items) == len(set((r[0], r[1]) for r in items)) == len(set(r[6] for r in items))
    for _, _, state, _, start, finish, key in items:
        assert starts[key] == ends[key] == int(state == 'finished')
        if state == 'finished':
            assert start <= finish
        else:
            assert start is None


(data / 'scripts/check.sh').write_text("""set -eu
echo "$QL_TRIGGER_ID" >> /ql/data/test-starts
if [ "$2" = gate ]; then
  while [ ! -f /ql/data/open-gate ]; do sleep .05; done
else
  sleep "$2"
fi
echo "$QL_TRIGGER_ID" >> /ql/data/test-ends
""")
api('system/config/cron-concurrency', {'cronConcurrency': 2}, 'PUT')
# Warm the history, then hold both permits across two scheduled times.
# At release, eight short jobs and a repeat compete with the older long job.
warm = int(time.time()) + 6
older, newer = warm + 9, warm + 15
long_job = plan('heavy', '1.3', [warm, older, newer])
for i in range(8):
    plan('light' + str(i), '.38', [warm, newer])
gates = [plan('gate' + str(i), 'gate', [warm + 50]) for i in range(2)]
until(lambda: settled(warm, warm, 9))
assert all(r[2] == 'finished' for r in rows(warm, warm))
for gate in gates:
    api('crons/run', [gate], 'PUT')
until(lambda: db.execute("SELECT COUNT(*) FROM CronTriggers WHERE state='running' AND source='manual'").fetchone()[0] == 2)
assert time.time() < older
try:
    until(lambda: len(rows(older, newer)) == 10)
    assert all(r[2] == 'queued' for r in rows(older, newer))
finally:
    (data / 'open-gate').touch()
until(lambda: settled(older, newer, 10))
batch = rows(older, newer)
witnesses(batch)
previous, repeat = [r for r in batch if r[0] == long_job]
assert previous[2] == 'finished'
assert repeat[2] == 'finished' or repeat[2:4] == ('skipped', 'overlap')
if repeat[2] == 'finished':
    assert repeat[4] >= previous[5]
rank = 1 + sum(r[4] is not None and r[4] < previous[4] for r in batch)
print(json.dumps(dict(olderRank=rank, olderWaitMs=previous[4]-older*1000,
                      completed=sum(r[2] == 'finished' for r in batch),
                      repeatOverlap=repeat[2] == 'skipped')), flush=True)

# Under genuine overlap, preserve the original single-instance and pending
# policies. Multiple instances must still be able to run at the same time.
api('system/config/cron-concurrency', {'cronConcurrency': 6}, 'PUT')
start = int(time.time()) + 4
times = [start, start + 2]
single = plan('single', '4', times)
pending = plan('pending', '4', times, skip_if_pending=True)
multi = plan('multi', '4', times, allow_multiple_instances=1)
until(lambda: settled(*times, 6))
checks = rows(*times)
witnesses(checks)
by_cron = {key: [r for r in checks if r[0] == key] for key in (single, pending, multi)}
for key, reason in [(single, 'overlap'), (pending, 'pending')]:
    initial, second = by_cron[key]
    assert initial[2] == 'finished' and second[2:4] == ('skipped', reason)
    assert initial[4] < second[5] < initial[5]
initial, second = by_cron[multi]
assert initial[2] == second[2] == 'finished' and initial[4] < second[4] < initial[5]
assert db.execute('PRAGMA integrity_check').fetchone() == ('ok',)
assert not db.execute('PRAGMA foreign_key_check').fetchall()
assert db.execute('SELECT COUNT(*) FROM CronBoundExitConflicts').fetchone() == (0,)
print('single, pending, multi, witnesses and integrity OK', flush=True)
assert rank <= 2 and all(r[2] == 'finished' for r in batch), 'earlier periodic work lost to newer work'
