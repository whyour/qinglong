#!/usr/bin/env python3
"""Probe the standalone supervisor protocol, independently of the queue."""
import hashlib
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import tempfile
import time

assert __debug__ and Path('/.dockerenv').is_file() and os.environ['QL_RUST_PANEL'] == '1'


def supervise(command, permit=b'run\n', sink=None, duplex=False, combined=False):
    with tempfile.TemporaryDirectory() as path, socket.socket() as guard:
        root = Path(path)
        key = 'run-1'
        local, remote = socket.socketpair()
        # Keep fd 3 open across the Python launcher closing other descriptors.
        with local, remote:
            if duplex:
                channel = dict(stdin=remote)
            else:
                assert 3 in (guard.fileno(), local.fileno(), remote.fileno()) or os.fstat(3)
                channel = dict(stdin=subprocess.PIPE, pass_fds=(3, remote.fileno()),
                               preexec_fn=lambda: os.dup2(remote.fileno(), 3))
            # The old reporter argument is still required but no longer executed.
            with subprocess.Popen(['/proc/1/exe', '--supervise', command, str(os.getpid()), root / key, ''],
                                  cwd=root, **channel,
                                  stdout=sink or subprocess.PIPE, stderr=sink if combined else subprocess.PIPE,
                                  env=dict(os.environ, QL_TRIGGER_ID=key,
                                           QL_SUPERVISOR_LOG_BOUND='1' if combined else '')) as child:
                remote.close()
                fields = Path('/proc', str(child.pid), 'stat').read_text().rsplit(') ', 1)[1].split()
                birth = 'crond:{}:{}:{}'.format(child.pid, fields[19],
                                                Path('/proc/sys/kernel/random/boot_id').read_text().strip())
                time.sleep(.04)
                assert not list(root.iterdir()) and child.poll() is None
                before = time.time_ns() // 1000000
                if duplex:
                    local.sendall(permit)
                    local.shutdown(socket.SHUT_WR)
                stdout, stderr = child.communicate(None if duplex else permit, timeout=12)
                after = time.time_ns() // 1000000
                stamp = local.recv(64)
                if permit != b'run\n':
                    proof = '.unstarted.' + key + '.' + hashlib.sha256(birth.encode()).hexdigest()
                    assert child.returncode == 125 and not stamp
                    assert [x.name for x in root.iterdir()] == [proof]
                    return
                assert before <= int(stamp) <= after
                marker = json.loads((root / key).read_bytes())
                assert marker['version'] == 1 and int(stamp) <= marker['time'] <= after
                parts = [key, marker['code'], marker['signal'], marker['time']]
                digest = hashlib.sha256(json.dumps(parts, separators=(',', ':')).encode()).hexdigest()
                assert marker['checksum'] == digest
                assert any(f.stat().st_size == 0 for f in root.glob('.pending.*.full-*-' + digest + '-*'))
                if child.returncode < 0:
                    assert marker['signal'] == signal.Signals(-child.returncode).name and marker['code'] is None
                else:
                    assert marker['code'] == child.returncode and marker['signal'] is None
                return child.returncode, stdout, stderr, (root / 'adopted').exists()


supervise('touch forbidden', b'', duplex=True)
supervise('touch forbidden', b'run\nx', duplex=True)
assert supervise('test /proc/$$/fd/0 -ef /dev/null && test ! -e /proc/$$/fd/3', duplex=True)[0] == 0
supervise('touch forbidden', b'')
supervise('touch forbidden', b'run\nx')
assert supervise('test ! -e /proc/$$/fd/3 || exit 19; echo out; echo err >&2; exit 17') == (
    17, b'out\n', b'err\n', False)
assert supervise('kill -TERM $$')[0] == -signal.SIGTERM
assert supervise('(sleep .2; touch adopted) >/dev/null 2>&1 & exit 0')[3]
with tempfile.TemporaryDirectory() as tmp, (Path(tmp) / 'job.log').open('a+b') as log:
    # Both channels exceed pipe capacity. The receipt and complete log must
    # still arrive when stdout and stderr share an append destination.
    command = ('test /proc/$$/fd/1 -ef /proc/$$/fd/2 || exit 19; '
               'head -c 131072 /dev/zero; head -c 131072 /dev/zero >&2; echo tail >&2; exit 7')
    assert supervise(command, sink=log, duplex=True, combined=True)[0] == 7
    log.seek(0)
    assert log.read() == bytes(262144) + b'tail\n'
with tempfile.TemporaryDirectory() as tmp, (Path(tmp) / 'job.log').open('a+b') as log:
    # A descendant may retain both writers while waiting for its parent to
    # disappear. An EOF-only relay would deadlock before waitpid here.
    command = ('leader=$$; (while kill -0 "$leader" 2>/dev/null; do sleep .02; done; '
               'head -c 131072 /dev/zero; echo child >&2; touch adopted) & exit 9')
    code, _, _, adopted = supervise(command, sink=log, duplex=True, combined=True)
    assert code == 9 and adopted
    log.seek(0)
    assert log.read() == bytes(131072) + b'child\n'
    assert supervise('exec >/dev/null 2>&1; sleep .1; exit 11',
                     sink=log, duplex=True, combined=True)[0] == 11
    assert supervise('kill -TERM $$', sink=log, duplex=True, combined=True)[0] == -signal.SIGTERM
with open('/dev/full', 'wb') as full:
    assert supervise('head -c 1048576 /dev/zero', sink=full)[0] == 0
print('Supervisor gate, receipt, descriptors, signal, adopted child and full log sink OK', flush=True)
