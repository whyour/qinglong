"""Interrupt the real Python supervisor at the requested publication boundary."""
import os
import pathlib
import runpy
import signal
import sys
import time

stage, finish, script, marker, owner = sys.argv[1:]
time.time_ns = lambda: int(finish) * 1_000_000


def checkpoint(point):
    if point == stage:
        ready = pathlib.Path(os.environ['QL_DATA_DIR']) / 'publisher-ready'
        pending = ready.with_suffix('.tmp')
        pending.write_text(point)
        pending.replace(ready)
        signal.pause()


writes = 0


class TempFile:
    def __init__(self, file, first):
        self.first = first
        self.file = file

    def __getattr__(self, name):
        return getattr(self.file, name)

    def close(self):
        self.file.close()
        checkpoint('after-write' if self.first else 'after-mirror')

    def __enter__(self):
        self.file.__enter__()
        if not self.first and stage == 'partial':
            self.file.write('{"code":')
            self.file.flush()
            checkpoint('partial')
        return self.file

    def __exit__(self, *args):
        self.file.__exit__(*args)
        checkpoint('after-write' if self.first else 'after-mirror')


link = os.link


def publish(source, dest):
    checkpoint('before-link')
    link(source, dest)
    checkpoint('after-link')


os.link = publish
sys.argv = [script, 'exit 23', owner, marker, '', '']
module = runpy.run_path(script)
main = module['main']
open_temp = module['open_receipt_file']


def create(directory, prefix):
    global writes
    first = writes == 0
    writes += 1
    checkpoint('before-write' if first else 'before-mirror')
    file, name = open_temp(directory, prefix)
    return TempFile(file, first), name


main.__globals__['open_receipt_file'] = create
status = main()
checkpoint('published')
sys.exit(status)
