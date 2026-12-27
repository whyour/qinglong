#!/usr/bin/env python3
"""Measure only our own disposable standalone-bundle containers from dev.

Run one job per fresh directory, after building both packages. Read cgroup
counters from the host so a sampler never shares the test container's CPU.
"""
import collections
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import time

mem, first, second = sys.argv[1:]
root = Path.cwd()
assert root == Path(os.environ['QL_DEV_FIXTURE'])
assert str(root).startswith(('/tmp/ql-rustpanel.', '/tmp/ql-native.'))
name = f'ql-bundle-{mem}-{root.suffix[1:]}'.lower()
result = root / 'samples.json'
data = []
interval = 0.25


def inspect_pid():
    proc = subprocess.run(['docker', 'inspect', '--type=container', '--format={{.State.Pid}}', name],
                          capture_output=True, text=True)
    if proc.returncode == 0 and proc.stdout.strip().isdigit() and int(proc.stdout) > 1:
        return Path('/proc') / proc.stdout.strip()


def read_fields(path):
    return {key: int(value) for key, value in (line.split() for line in path.read_text().splitlines())}


def sample(process):
    cgroup = next(line[3:] for line in (process / 'cgroup').read_text().splitlines() if line.startswith('0::'))
    assert cgroup != '/' and '..' not in Path(cgroup).parts
    group = Path('/sys/fs/cgroup') / cgroup.lstrip('/')
    assert int((group / 'memory.max').read_text()) == int(mem) * 1048576
    cpu = read_fields(group / 'cpu.stat')
    events = read_fields(group / 'memory.events')
    memory = read_fields(group / 'memory.stat')
    current = int((group / 'memory.current').read_text())
    phase = 'startup'
    worker = 0
    if (process / 'exe').resolve().name in ('qinglong-server', 'qinglong-runtime-shadow'):
        phase = 'serving'
        path = process / 'cwd' / '.tmp/panel-upgrade.json'
        if path.is_file():
            state = json.loads(path.read_text())
            if state['status'] in ('starting', 'running', 'restarting'):
                phase = state['action'] + '/' + state['phase']
    for pid in (group / 'cgroup.procs').read_text().splitlines():
        child = Path('/proc') / pid
        try:
            if b'--stage-upgrade' in (child / 'cmdline').read_bytes().split(b'\0'):
                worker = max(worker, rss(child))
        except (OSError, StopIteration):
            pass
    return [round(time.monotonic(), 3), phase, current, memory['anon'], memory['file'], rss(process),
            worker, cpu['usage_usec'], events['max'], events['oom'], events['oom_kill']]


def rss(process):
    return int(next(l.split()[1] for l in (process / 'status').read_text().splitlines() if l.startswith('VmRSS:')))


def summary():
    groups = collections.defaultdict(list)
    cpu = 0
    for prev, curr in zip(data, data[1:]):
        cpu += max(0, curr[7] - prev[7])
    for row in data:
        groups[row[1]].append(row)
    return dict(sampleIntervalMs=250, samples=len(data), cpuSeconds=round(cpu / 1e6, 3),
                phases={phase: dict(samples=len(rows), maxCgroupBytes=max(r[2] for r in rows),
                                    maxAnonBytes=max(r[3] for r in rows), maxFileBytes=max(r[4] for r in rows),
                                    maxPid1KiB=max(r[5] for r in rows), maxWorkerKiB=max(r[6] for r in rows))
                        for phase, rows in groups.items()})


run = subprocess.Popen(['bash', 'server/tools/standalone-bundle.sh', mem, first, second])
proc = None
try:
    while run.poll() is None:
        try:
            if proc is None or not proc.exists():
                proc = inspect_pid()
            if proc is not None:
                data.append(sample(proc))
        except (OSError, StopIteration, KeyError, ValueError):
            proc = None
        time.sleep(interval)
finally:
    code = run.wait()
    result.write_text(json.dumps(summary(), indent=2) + '\n')
if code:
    sys.exit(code)
assert len(data) > 10 and max(r[6] for r in data) > 0
assert all(r[9:] == [0, 0] for r in data)
report = json.loads(next(root.glob('*' + mem + '.json')).read_text())
delays = sorted(r[0] for r in report['timingMs'])
print('Validated', len(delays), 'slots, start median/max ms', statistics.median(delays), max(delays))
