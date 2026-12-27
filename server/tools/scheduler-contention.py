#!/usr/bin/env python3
"""Exercise HTTP admission, scheduler writers and live receipts in a disposable dev panel."""
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import fcntl
import http.client
import json
import os
from pathlib import Path
import sqlite3
import threading
import time

data = Path('/ql/data')
if not __debug__ or not Path('/.dockerenv').is_file() or os.environ.get('QL_TEST_NATIVE_ONLY') != 'absent':
    raise SystemExit('disposable native panel required')
assert os.environ['QL_RUST_CRON_HANDOFF'] == 'standalone'
assert Path('/sys/fs/cgroup/cpu.max').read_text().split() == ['100000', '100000']
assert int(Path('/sys/fs/cgroup/memory.max').read_text()) == 256 << 20
assert Path('/sys/fs/cgroup/memory.swap.max').read_text().strip() == '0'
token = (data / 'session').read_text()
db = sqlite3.connect(data / 'db/database.sqlite', timeout=5, isolation_level=None)
assert db.execute('SELECT COUNT(*) FROM Crontabs').fetchone() == (0,)
assert db.execute('PRAGMA journal_mode').fetchone()[0] in ('truncate', 'delete', 'persist')


def request(route, body=None, method='GET', allow_busy=False):
    started = time.monotonic()
    with closing(http.client.HTTPConnection('127.0.0.1', 5700, timeout=12)) as conn:
        conn.request(method, '/panel/api/' + route, json.dumps(body) if body is not None else None,
                     {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
        reply = conn.getresponse()
        raw = reply.read()
        if allow_busy and reply.status in (500, 503):
            return reply.status, round(1000 * (time.monotonic() - started))
        assert reply.status == 200, (route, reply.status)
        message = json.loads(raw)
        assert message['code'] == 200
        if allow_busy:
            assert isinstance(message['data']['data'], list)
            return 200, round(1000 * (time.monotonic() - started))
        return message.get('data')


def check_ready():
    assert request('user')['username'] == 'isolated'
    health = request('health')
    assert health['status'] == 'ok' and all(health['services'].values())
    assert request('crons?page=1&size=10')['total'] == 1


def wait_until(predicate):
    deadline = time.monotonic() + 12
    while not predicate():
        assert time.monotonic() < deadline, 'timeout'
        time.sleep(.02)


def burst(n, pause, release):
    barrier = threading.Barrier(n + 1, timeout=8)

    def client():
        barrier.wait()
        return request('crons?page=1&size=10', allow_busy=True)

    with ThreadPoolExecutor(max_workers=n) as pool:
        futures = [pool.submit(client) for _ in range(n)]
        try:
            barrier.wait()
            time.sleep(pause)
            early = sum(f.done() for f in futures)
        finally:
            release()
        results = [f.result() for f in futures]
    return dict(count=n, beforeRelease=early, status=dict(Counter(code for code, _ in results)),
                maxMs=max(ms for _, ms in results))


# Let a supervisor exit while a second publisher holds the shared directory
# lock. Releasing it must allow exactly one settlement for this ID.
(data / 'scripts/receipts.sh').write_text('''set -eu
echo "$QL_TRIGGER_ID" >> /ql/data/probe-begins
while [ ! -f /ql/data/probe-open ]; do sleep .04; done
echo "$QL_TRIGGER_ID" >> /ql/data/probe-ends
''')
request('system/config/cron-concurrency', {'cronConcurrency': 8}, 'PUT')
# One cron and a regular calendar avoid passing extra scheduling options to
# the manual path. The first slot also probes a concurrent SQLite writer.
due = int(time.time()) + 5
cron = request('crons', dict(name='receipt-check', command='bash /ql/data/scripts/receipts.sh',
                             schedule=f'{due % 60} * * * * *'), 'POST')['id']
check_ready()
time.sleep(max(0, due - time.time() - .4))
db.execute('BEGIN IMMEDIATE')
time.sleep(max(0, due - time.time() + .15))
writer = burst(8, 1, db.rollback)
assert writer['status'] == {200: 8}
wait_until(lambda: (data / 'probe-begins').exists())
key, = (data / 'probe-begins').read_text().splitlines()
fd = os.open(data / 'db', os.O_DIRECTORY | os.O_RDONLY)
try:
    fcntl.flock(fd, fcntl.LOCK_SH)
    (data / 'probe-open').touch()
    wait_until(lambda: (data / 'db/cron-exits' / key).is_file())
    time.sleep(.15)
    receipt = burst(8, .6, lambda: fcntl.flock(fd, fcntl.LOCK_UN))
finally:
    os.close(fd)
assert receipt['status'] == {200: 8}
wait_until(lambda: db.execute("SELECT state,exit_code,counted FROM CronTriggers WHERE id=?",
                              (key,)).fetchone() == ('finished', 0, 1))
assert (data / 'probe-ends').read_text().splitlines() == [key]
check_ready()

# Deliberate overload. Neither a full queue nor expiration may bypass
# authentication or leave a permit held after the lock is released.
for name, count, hold in [('full', 48, .65), ('timeout', 16, 2.45)]:
    db.execute('BEGIN EXCLUSIVE')
    result = burst(count, hold, db.rollback)
    if name == 'full':
        assert result['status'].get(503, 0) > 0, result
    else:
        # The SQLite busy timeout and the admission deadline are both
        # two seconds. The first four readers may free their slots first.
        assert result['status'].get(500, 0) + result['status'].get(503, 0) > 0, result
    # SQLite queries that already hold a permit report a read error (500)
    # after two seconds. A queued request expiring before it runs gets 503.
    assert result['status'].get(500, 0) <= (4 if name == 'timeout' else 0), result
    print(json.dumps({name: result}), flush=True)
    # A scheduler writer may also have hit SQLITE_BUSY. Give its normal
    # retry and health refresh a bounded interval with no injected lock.
    time.sleep(1)
    check_ready()
    assert burst(16, .02, lambda: None)['status'] == {200: 16}
assert db.execute("SELECT COUNT(*) FROM CronTriggers WHERE cron_id=?", (cron,)).fetchone() == (1,)
assert db.execute('PRAGMA integrity_check').fetchone() == ('ok',)
assert not db.execute('PRAGMA foreign_key_check').fetchall()
for table in ['CronConcurrencyLeases', 'CronConcurrencyWaiters', 'CronBoundExitConflicts']:
    assert db.execute('SELECT COUNT(*) FROM ' + table).fetchone() == (0,)
print(json.dumps(dict(writer=writer, receipt=receipt, recovered=True)), flush=True)
