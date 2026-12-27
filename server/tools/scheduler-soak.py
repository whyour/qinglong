#!/usr/bin/env python3
"""Exercise an upgraded standalone panel. Run inside the disposable bundle fixture only."""
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import hashlib
import http.client
import json
import math
import os
from pathlib import Path
import shutil
import sqlite3
import statistics
import sys
import time

data = Path('/ql/data')
cg = Path('/sys/fs/cgroup')
duration = int(sys.argv[1])
assert __debug__ and Path('/.dockerenv').exists() and os.environ['QL_TEST_NATIVE_ONLY'] == 'absent'
assert not shutil.which('node') and os.environ['QL_RUST_PANEL'] == '1'
assert 60 <= duration <= 14400 and duration % 6 == 0
assert (cg / 'cpu.max').read_text().split() == ['100000', '100000']
assert (cg / 'memory.max').read_text().strip() == str(256 << 20)
assert (cg / 'memory.swap.max').read_text().strip() == '0'
proof = json.loads((data / 'proof.json').read_text())
commit = proof['transitions'][-1]['commit']
token = (data / 'session').read_text()
db = sqlite3.connect((data / 'db/database.sqlite').as_uri() + '?mode=ro', uri=True, timeout=5)
limit, lanes, clients = 8, 24, 16
routes = ('health', 'user', 'crons?page=1&size=10', 'crons/views', 'system/config')


def call(route, method='GET', body=None):
    with closing(http.client.HTTPConnection('127.0.0.1', 5700, timeout=10)) as conn:
        conn.request(method, '/panel/api/' + route, json.dumps(body) if body is not None else None,
                     {'Content-Type': 'application/json', 'Authorization': 'Bearer ' + token})
        res = conn.getresponse()
        if res.status == 503:
            # Distinguish a failed scheduler probe from HTTP admission.
            body = res.read()
            status = '503/scheduler' if route == 'health' and b'"grpc":false' in body else '503/http'
            raise AssertionError((route, status))
        assert res.status == 200, (route, res.status)
        envelope = json.load(res)
        assert envelope['code'] == 200, (route, envelope['code'])
        value = envelope.get('data')
        if route == 'health':
            assert value['status'] == 'ok' and all(value['services'].values())
            assert value['build']['sourceCommit'] == commit
        if route == 'user':
            assert value['username'] == 'isolated'
        if route == 'system/config':
            assert value['info']['cronConcurrency'] == limit
        return value


def until(predicate):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(.05)
    raise AssertionError('supervisor failed to settle')


def task(name, command, schedule='0 0 0 1 1 *'):
    return call('crons', 'POST', dict(name=name, command=command, schedule=schedule))['id']


def manual(name, command, expected, code=None):
    helper = data / 'scripts' / (name + '.sh')
    helper.write_text(command + '\n')
    cron = task(name, 'bash ' + str(helper))
    trigger = call('crons/run', 'PUT', [cron])[0]['triggerId']

    def current():
        return db.execute('SELECT state, exit_code, counted, command_started_at, log_path '
                          'FROM CronTriggers WHERE id=?', (trigger,)).fetchone()

    if expected == 'stopped':
        # Opening the redirected file precedes writing the PID. An empty
        # name resolves to /proc itself and can never disappear after stop.
        marker = data / 'descendant'
        until(lambda: marker.exists() and marker.read_bytes().endswith(b'\n'))
        pid = marker.read_text().strip()
        assert pid.isdecimal() and int(pid) > 1
        child = Path('/proc', pid)
        assert child.exists()
        call('crons/stop', 'PUT', [cron])
        until(lambda: not child.exists())
    until(lambda: current()[0] == expected)
    state, actual, counted, started, path = current()
    assert started and (expected == 'stopped' or (counted == 1 and code == actual)), (state, actual, counted)
    if name == 'nonzero':
        text = (data / 'log' / path).read_text()
        assert 'out-test' in text and 'err-test' in text


def fields(file):
    return {k: int(v) for k, v in (line.split() for line in (cg / file).read_text().splitlines())}


def sample():
    mem = fields('memory.stat')
    pid = Path('/proc/1')
    status = {line.split(':', 1)[0]: int(line.split()[1])
              for line in (pid / 'status').read_text().splitlines()
              if line.startswith(('VmRSS:', 'RssAnon:', 'RssFile:', 'Threads:', 'VmHWM:'))}
    live, queue = db.execute('SELECT (SELECT COUNT(*) FROM CronConcurrencyLeases), '
                             '(SELECT COUNT(*) FROM CronConcurrencyWaiters)').fetchone()
    assert 0 <= live <= limit
    return dict(at=time.time_ns() // 1000000, rssKiB=status['VmRSS'], fd=len(list((pid / 'fd').iterdir())),
                threads=status['Threads'], anonKiB=status['RssAnon'], fileKiB=status['RssFile'],
                highWaterKiB=status['VmHWM'],
                anon=mem['anon'], cpu=fields('cpu.stat')['usage_usec'], live=live, queue=queue)


def describe(values):
    data = sorted(values)
    assert data
    return dict(n=len(data), p50=statistics.median(data), p95=data[math.ceil(.95 * len(data))-1],
                p99=data[math.ceil(.99 * len(data))-1], maximum=max(data))


def client(lane):
    records = []
    for i in range(duration * 2):
        target = start + i / 2
        time.sleep(max(0, target - time.monotonic()))
        before = time.monotonic()
        route = routes[(i + lane) % len(routes)]
        try:
            call(route)
            error = None
        except Exception as e:
            error = route + '/' + type(e).__name__
            if isinstance(e, AssertionError) and e.args and isinstance(e.args[0], tuple):
                error += '/' + str(e.args[0][1])
        elapsed = round((time.monotonic() - before) * 1000)
        if error:
            print('request failed', error, 'at', time.time_ns() // 1000000, 'elapsedMs', elapsed, flush=True)
        records.append((route, elapsed, error, round((before - target) * 1000)))
    return records


call('system/config/cron-concurrency', 'PUT', {'cronConcurrency': limit})
for route in routes:
    call(route)
instance = call('health')['build']['instanceId']
manual('nonzero', 'echo out-test; echo err-test >&2; exit 17', 'failed', 17)
manual('orphan', '(sleep .3; echo reaped > /ql/data/reaped) >/dev/null 2>&1 & exit 0', 'finished', 0)
assert (data / 'reaped').read_text().strip() == 'reaped'
manual('cancel', 'sleep 100 & echo $! > /ql/data/descendant; wait', 'stopped')
print('Verified stderr/stdout, nonzero exit, orphan wait and process-tree stop', flush=True)
# A real SHA-256 computation and bounded, append-only witnesses for each launch.
payload = data / 'soak.bin'
payload.write_bytes(b'Q' * (4 << 20))
checksum = hashlib.sha256(payload.read_bytes()).hexdigest()
script = data / 'scripts' / 'soak.sh'
script.write_text('''set -eu
echo "$QL_TRIGGER_ID $EPOCHREALTIME" >> /ql/data/soak-starts
echo "''' + checksum + '''  /ql/data/soak.bin" | sha256sum -c - >/dev/null
sleep .25
echo "$QL_TRIGGER_ID" >> /ql/data/soak-ends
''')
ids = [task('lane-' + str(i), 'bash /ql/data/scripts/soak.sh ' + str(i), '*/6 * * * * *') for i in range(lanes)]
watch = db.execute("SELECT id FROM Crontabs WHERE name='watch'").fetchone()[0]
assert len(set(ids + [watch])) == lanes + 1
# Only include complete simultaneous waves after registration. Use absolute
# times so dropped first/last waves and stalled HTTP clients cannot disappear.
first = (int(time.time()) // 6 + 2) * 6
last = first + duration
start = time.monotonic() + first - time.time()
snapshots = []
with ThreadPoolExecutor(max_workers=clients) as pool:
    pending = [pool.submit(client, i) for i in range(clients)]
    for tick in range(duration * 4 + 1):
        time.sleep(max(0, start + tick / 4 - time.monotonic()))
        snapshots.append(sample())
        if tick % 240 == 0:
            complete = db.execute("SELECT COUNT(*) FROM CronTriggers WHERE scheduled_at>=? AND state='finished'",
                                  (first * 1000,)).fetchone()[0]
            print('seconds', tick // 4, 'settled', complete, 'RSS KiB', snapshots[-1]['rssKiB'],
                  'queue peak', max(s['queue'] for s in snapshots), flush=True)
    requests = [record for future in pending for record in future.result()]
assert time.monotonic() >= start + duration
assert call('health')['build']['instanceId'] == instance

query = """SELECT id,cron_id,scheduled_at,queued_at,started_at,command_started_at,finished_at,
           state,exit_code,counted FROM CronTriggers WHERE scheduled_at>=? AND scheduled_at<?
           ORDER BY scheduled_at,cron_id"""
rows = db.execute(query, (first * 1000, last * 1000)).fetchall()
expected = {(cron, t * 1000) for cron in ids + [watch] for t in range(first, last, 6)}
actual = [(r[1], r[2]) for r in rows]
states = Counter(r[7] for r in rows)
errors = Counter(x[2] for x in requests if x[2] is not None)
print('expected', len(expected), 'states', states, 'requests', len(requests), 'errors', errors, flush=True)


# Preserve the measured window even when a later acceptance assertion fails.
# No account data, commands or trigger IDs leave this fixture.
def record_waves():
    waves = [[] for _ in range(duration // 6)]
    for row in rows:
        waves[(row[2] // 1000 - first) // 6].append(row)
    summary = []
    for wave in waves:
        heavy = next((r for r in wave if r[1] == watch), None)
        started = [r for r in wave if r[4] is not None and r[5] is not None]
        light = [r[4] - r[3] for r in started if r[1] != watch]
        item = dict(count=len(wave), finished=sum(r[7] == 'finished' for r in wave),
                    skipped=sum(r[7] == 'skipped' for r in wave),
                    maxStartMs=max((r[5] - r[2] for r in started), default=None),
                    maxLightWaitMs=max(light, default=None),
                    lateStarts=sum(r[5] - r[2] >= 6000 for r in started),
                    # Skips also have a settlement timestamp, but never ran.
                    lateFinishes=sum(r[7] == 'finished' and r[6] is not None and r[6] - r[2] >= 6000
                                     for r in started))
        if heavy and heavy[4] is not None and heavy[5] is not None:
            item.update(heavyRank=1 + sum(r[4] < heavy[4] for r in started),
                        heavyWaitMs=heavy[4] - heavy[3], heavyStartMs=heavy[5] - heavy[2])
            if heavy[6] is not None:
                item['heavyFinishMs'] = heavy[6] - heavy[2]
        summary.append(item)
    report = dict(first=first, last=last, waves=summary, httpMs=describe(r[1] for r in requests),
                  errors=sum(errors.values()), states=states)
    (data / 'soak-waves.json').write_text(json.dumps(report) + '\n')


record_waves()
assert len(actual) == len(set(actual)) and set(actual) == expected
assert all(r[7:] == ('finished', 0, 1) and r[2] <= r[3] <= r[4] <= r[5] <= r[6] for r in rows)
assert len(set(r[0] for r in rows)) == len(rows)
assert len(requests) == clients * duration * 2
assert db.execute('PRAGMA integrity_check').fetchone() == ('ok',)
assert not db.execute('PRAGMA foreign_key_check').fetchall()
logs = db.execute("""SELECT t.id,t.log_path,i.log_path FROM CronTriggers t
    JOIN RunningInstances i ON i.id=t.instance_id AND i.cron_id=t.cron_id
    WHERE t.scheduled_at>=? AND t.scheduled_at<?""", (first * 1000, last * 1000)).fetchall()
assert len(logs) == len(rows) == len(set(path for _, path, _ in logs))
for key, path, copy in logs:
    assert copy == path and path.endswith('-' + key + '.log')
    assert (data / 'log' / path).stat().st_size > 0
assert db.execute('SELECT COUNT(*) FROM CronBoundExitConflicts').fetchone() == (0,)
begins = [line.split() for line in (data / 'soak-starts').read_text().splitlines()]
stamps = {key: int(float(ts) * 1000) for key, ts in begins}
assert len(stamps) == len(begins)
ends = Counter((data / 'soak-ends').read_text().splitlines())
heavy = Counter((data / 'starts').read_text().splitlines())
events = []
script_ms = []
for key, cron, due, queued, taken, launched, done, *_ in rows:
    events.extend(((taken, 1), (done, -1)))
    if cron == watch:
        assert heavy[key] == 1
    else:
        assert ends[key] == 1 and due <= stamps[key] <= done
        script_ms.append(stamps[key] - due)
peak = active = 0
for _, delta in sorted(events):
    active += delta
    peak = max(peak, active)
assert peak == limit and active == 0 and max(s['queue'] for s in snapshots) > 0
assert fields('memory.events')['oom'] == fields('memory.events')['oom_kill'] == 0
cpu = (snapshots[-1]['cpu'] - snapshots[0]['cpu']) / 1e6
report = dict(source=commit, seconds=duration, first=first, last=last, interval=6,
              measuredSeconds=round((snapshots[-1]['at'] - snapshots[0]['at']) / 1000, 3),
              clients=clients, lanes=lanes, heavy=duration // 6, expected=len(expected), states=states, logs=len(logs),
              errors=errors, concurrency=limit, overlapPeak=peak, maxQueue=max(s['queue'] for s in snapshots),
              cpuSeconds=round(cpu, 3), cpuPercent=round(100 * cpu / duration, 2),
              memoryEvents=fields('memory.events'), maxAnon=max(s['anon'] for s in snapshots),
              maxThreads=max(s['threads'] for s in snapshots),
              highWaterKiB=snapshots[-1]['highWaterKiB'],
              maxFd=max(s['fd'] for s in snapshots), maxRssKiB=max(s['rssKiB'] for s in snapshots),
              startRssKiB=statistics.median(s['rssKiB'] for s in snapshots[:240]),
              endRssKiB=statistics.median(s['rssKiB'] for s in snapshots[-240:]),
              httpMs=describe(r[1] for r in requests), clientLagMs=describe(r[3] for r in requests),
              routes={k: describe(r[1] for r in requests if r[0] == k) for k in routes},
              scheduleMs=describe(r[3]-r[2] for r in rows), waitMs=describe(r[4]-r[3] for r in rows),
              gateMs=describe(r[5]-r[4] for r in rows), commandMs=describe(r[5]-r[2] for r in rows),
              scriptMs=describe(script_ms), finishMs=describe(r[6]-r[2] for r in rows),
              minutes=[dict(minute=m+1, rssKiB=statistics.median(s['rssKiB'] for s in snapshots[m*240:(m+1)*240]),
                            anonKiB=statistics.median(s['anonKiB'] for s in snapshots[m*240:(m+1)*240]),
                            fileKiB=statistics.median(s['fileKiB'] for s in snapshots[m*240:(m+1)*240]),
                            threads=max(s['threads'] for s in snapshots[m*240:(m+1)*240]),
                            fd=statistics.median(s['fd'] for s in snapshots[m*240:(m+1)*240]),
                            commandMs=describe(r[5]-r[2] for r in rows if (r[2]//1000-first)//60 == m))
                       for m in range(duration // 60)])
(data / 'soak.json').write_text(json.dumps(report, indent=2) + '\n')
assert not errors, errors
print('Verified all planned slots, launch/exit witnesses, concurrency, health and database integrity', flush=True)
