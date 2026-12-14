#!/usr/bin/env python3
"""Sample a dev fixture's SQLite RESERVED byte from outside the test cgroup."""
import fcntl
import json
import os
from pathlib import Path
import platform
import sqlite3
import struct
import sys
import time

# Linux x86_64 struct flock, rollback-journal locking protocol. F_GETLK only
# queries existing locks. Never request or release a lock on the live file.
RESERVED = 0x40000001


def sample(root, database):
    done = root / 'done'
    while not database.exists() and not done.exists():
        time.sleep(.2)
    if done.exists():
        return
    request = struct.pack('hhqqi', fcntl.F_WRLCK, os.SEEK_SET, RESERVED, 1, 0)
    with database.open('rb') as db, (root / 'locks').open('x') as log:
        while not done.exists():
            answer = fcntl.fcntl(db.fileno(), fcntl.F_GETLK, request)
            held = struct.unpack_from('h', answer)[0] == fcntl.F_WRLCK
            log.write(f'{time.time_ns() // 1_000_000} {int(held)}\n')
            time.sleep(.005)


def report(root, database):
    assert (root / 'done').exists()
    soak = json.loads((root / 'soak.json').read_text())
    first, last = soak['first'] * 1000, soak['last'] * 1000
    assert last > first and (last - first) % 60000 == 0
    with sqlite3.connect(database.as_uri() + '?mode=ro', uri=True) as db:
        mode = db.execute('PRAGMA journal_mode').fetchone()[0]
        assert mode in ('delete', 'truncate', 'persist')
    minutes = [[0, 0] for _ in range((last - first) // 60000)]
    previous, largest = first, 0
    with (root / 'locks').open() as log:
        for row in log:
            t, held = map(int, row.split())
            if first <= t < last:
                assert previous <= t and held in (0, 1)
                largest = max(largest, t - previous)
                previous = t
                minute = minutes[(t - first) // 60000]
                minute[0] += 1
                minute[1] += held
    assert all(n for n, _ in minutes)
    total = sum(n for n, _ in minutes)
    locked = sum(held for _, held in minutes)
    print(json.dumps(dict(source=soak['source'], journal=mode, first=first, last=last,
                          samples=total, locked=locked, maxGapMs=max(largest, last - previous),
                          percent=round(100 * locked / total, 3),
                          minutePercent=[round(100 * held / n, 3) for n, held in minutes])))


if __name__ == '__main__':
    assert __debug__ and platform.system() == 'Linux' and platform.machine() == 'x86_64'
    action, directory = sys.argv[1:]
    folder = Path(directory).resolve(strict=True)
    assert str(folder).startswith(('/tmp/ql-native.', '/tmp/ql-rustpanel.'))
    {'sample': sample, 'report': report}[action](folder, folder / 'data/db/database.sqlite')
