#!/usr/bin/env python3
"""Linux integration check in a disposable standalone panel with no legacy reporter."""
from pathlib import Path
import os
import socket
import sqlite3
import subprocess
import tempfile
import time

assert __debug__ and Path('/.dockerenv').exists() and os.getenv('QL_RUST_PANEL') == '1'
exe = os.environ['QL_RUST_BIN']
live = Path(os.environ['QL_DATA_DIR']) / 'db/database.sqlite'


def exercise(mode):
    with tempfile.TemporaryDirectory() as scratch:
        root = Path(scratch)
        marker = root / 'cron-exits'
        if mode != 'no-marker':
            marker.mkdir()
        ident = os.urandom(32).hex()
        file = root / 'database.sqlite'
        db = sqlite3.connect(file, isolation_level=None)
        with sqlite3.connect(live.as_uri() + '?mode=ro', uri=True) as source:
            source.backup(db)
        task = db.execute('SELECT id FROM Crontabs LIMIT 1').fetchone()[0]
        local, gate = socket.socketpair()
        # This intermediate parent actually disappears before gate release.
        owner = os.fork()
        if not owner:
            local.close()
            proc = subprocess.Popen([exe, '--supervise', 'exit 7', str(os.getpid()), str(marker / ident),
                                     '--native-report'], stdin=gate, env=dict(os.environ, QL_TRIGGER_ID=ident))
            gate.sendall(('%d\n' % proc.pid).encode())
            os._exit(0)
        gate.close()
        local.settimeout(6)
        pid = int(local.recv(64))
        assert os.waitpid(owner, 0)[1] == 0
        fields = Path('/proc/%d/stat' % pid).read_text().rsplit(') ', 1)[1].split()
        boot = Path('/proc/sys/kernel/random/boot_id').read_text().strip()
        birth = 'crond:%d:%s:%s' % (pid, fields[19], boot)
        now = time.time_ns() // 1000000
        db.execute("""INSERT INTO CronTriggers (id, cron_id, owner, source, state, scheduled_at,
                    queued_at, started_at, observed_at, command_identity, counted)
                    VALUES (?, ?, 'rust-timer', 'node', 'running', ?, ?, ?, ?, ?, 0)""",
                   [ident, task, now, now, now, now, 'old' if mode == 'foreign' else birth])
        if mode == 'busy':
            db.execute('BEGIN IMMEDIATE')
        local.sendall(b'run\n')
        local.shutdown(socket.SHUT_WR)
        assert int(local.recv(64)) >= now
        local.close()
        for _ in range(500):
            stat = Path('/proc/%d/stat' % pid)
            try:
                if stat.read_text().rsplit(') ', 1)[1].startswith('Z '):
                    break
            except FileNotFoundError:
                break
            time.sleep(.01)
        else:
            raise TimeoutError('supervisor did not exit')
        if mode == 'busy':
            db.commit()

        def state():
            return db.execute('SELECT state,exit_code,counted FROM CronTriggers WHERE id=?', (ident,)).fetchone()

        if mode == 'no-marker':
            assert not marker.exists()
            marker.mkdir()
        else:
            assert (marker / ident).is_file()
        if mode in ('busy', 'foreign'):
            assert state() == ('running', None, 0), mode
            if mode == 'foreign':
                return
        else:
            assert state() == ('failed', 7, 1), (mode, state())
        for _ in range(2):
            subprocess.run([exe, '--recover-exits', str(file)], check=True, stdout=subprocess.DEVNULL)
            assert state() == ('failed', 7, 1)
            assert db.execute('PRAGMA quick_check').fetchone() == ('ok',)
        assert db.execute('SELECT COUNT(*) FROM CronLegacyExitBookings WHERE trigger_id=?', (ident,)).fetchone() == (1,)
        db.close()


for case in ('orphan', 'busy', 'no-marker', 'foreign'):
    exercise(case)
    print('reporter passed', case)
