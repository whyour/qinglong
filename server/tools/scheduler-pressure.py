#!/usr/bin/env python3
"""Inspect one disposable scheduler cgroup from its Linux host."""
import json
from pathlib import Path
import sys
import time


def pressure(path):
    some = next(line for line in path.read_text().splitlines() if line.startswith('some '))
    return int(some.split('total=')[1])


def sample(root, pid):
    proc = Path('/proc') / str(pid)
    line, = [s for s in (proc / 'cgroup').read_text().splitlines() if s.startswith('0::/')]
    group = Path('/sys/fs/cgroup') / line[4:]
    assert group != Path('/sys/fs/cgroup') and '..' not in group.parts
    assert (group / 'cpu.max').read_text().split() == ['100000', '100000']
    assert (group / 'memory.max').read_text().strip() == str(256 << 20)
    assert (group / 'memory.swap.max').read_text().strip() == '0'
    birth = (proc / 'stat').read_text().rsplit(') ', 1)[1].split()[19]
    with (root / 'cpu-samples').open('x') as out:
        while not (root / 'done').exists():
            assert (proc / 'stat').read_text().rsplit(') ', 1)[1].split()[19] == birth
            cpu = dict(row.split() for row in (group / 'cpu.stat').read_text().splitlines())
            run, wait, _ = map(int, (proc / 'schedstat').read_text().split())
            # schedstat is just the panel's main thread. Group throttling can
            # aggregate time across CPUs. Neither is a wall-clock percentage.
            counters = dict(at=time.time_ns() // 1000000, mono=time.monotonic_ns() // 1000000,
                            mainRunUs=run // 1000, mainWaitUs=wait // 1000,
                            cpuUs=int(cpu['usage_usec']), periods=int(cpu['nr_periods']),
                            throttled=int(cpu['nr_throttled']), throttleUs=int(cpu['throttled_usec']),
                            cpuSomeUs=pressure(group / 'cpu.pressure'),
                            ioSomeUs=pressure(group / 'io.pressure'),
                            memorySomeUs=pressure(group / 'memory.pressure'),
                            hostCpuSomeUs=pressure(Path('/proc/pressure/cpu')))
            out.write(json.dumps(counters, separators=(',', ':')) + '\n')
            time.sleep(.1)


def report(root):
    assert (root / 'done').exists()
    witness = json.loads((root / 'data/soak-waves.json').read_text())
    first = witness['first'] * 1000
    waves = witness['waves']
    with (root / 'cpu-samples').open() as stream:
        previous = json.loads(next(stream))
        assert previous['at'] <= first
        for line in stream:
            current = json.loads(line)
            index = (current['at'] - first) // 6000
            if 0 <= index < len(waves):
                counts = waves[index].setdefault('pressure', {})
                for key in current.keys() - {'at', 'mono'}:
                    counts[key] = counts.get(key, 0) + current[key] - previous[key]
                gap = current['mono'] - previous['mono']
                counts['sampleGapMs'] = max(counts.get('sampleGapMs', 0), gap)
                counts['samples'] = counts.get('samples', 0) + 1
            previous = current
    assert all('pressure' in wave for wave in waves)
    assert previous['at'] >= witness['last'] * 1000 - 1000
    print(json.dumps(witness, separators=(',', ':')))


if __name__ == '__main__':
    assert __debug__ and sys.platform == 'linux'
    action, directory, *args = sys.argv[1:]
    folder = Path(directory).resolve(strict=True)
    assert str(folder).startswith(('/tmp/ql-native.', '/tmp/ql-rustpanel.'))
    if action == 'sample':
        sample(folder, int(args[0]))
    elif action == 'report':
        report(folder)
    else:
        raise ValueError('expected sample or report')
