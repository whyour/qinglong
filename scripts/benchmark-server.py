"""Measure one Rust supervisor invocation through durable exit publication."""
import argparse
import hashlib
import json
import math
import os
import platform
import resource
import socket
import subprocess
import tempfile
import time
from pathlib import Path


def measure(binary, command, expected, size, permit=b'run\n'):
    with tempfile.TemporaryDirectory() as tmp:
        marker = Path(tmp) / 'bench-1'
        local, remote = socket.socketpair()
        with local, remote:
            before = resource.getrusage(resource.RUSAGE_CHILDREN)
            start = time.monotonic_ns()
            with subprocess.Popen(
                [binary, '--supervise', command, str(os.getpid()), marker, '-'],
                cwd=tmp, env={'PATH': os.environ['PATH'], 'QL_TRIGGER_ID': marker.name},
                stdin=remote, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            ) as child:
                remote.close()
                local.sendall(permit)
                local.shutdown(socket.SHUT_WR)
                try:
                    out, err = child.communicate(timeout=30)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()
                    raise
                elapsed = (time.monotonic_ns() - start) / 1e6
                after = resource.getrusage(resource.RUSAGE_CHILDREN)
                if child.returncode != expected or len(out) != size:
                    raise RuntimeError((command, child.returncode, len(out), err[:200]))
                if permit == b'run\n':
                    receipt = json.loads(marker.read_bytes())
                    payload = [marker.name, expected, None, receipt['time']]
                    checksum = hashlib.sha256(json.dumps(payload, separators=(',', ':')).encode()).hexdigest()
                    if receipt['code'] != expected or receipt['signal'] is not None or receipt['checksum'] != checksum:
                        raise RuntimeError('Invalid exit receipt')
                elif marker.exists() or not list(marker.parent.glob('.unstarted.bench-1.*')):
                    raise RuntimeError('Missing denied-launch proof')
                return dict(wallMs=elapsed, bytes=len(out), code=child.returncode,
                            userMs=(after.ru_utime - before.ru_utime) * 1000,
                            systemMs=(after.ru_stime - before.ru_stime) * 1000)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('binary', type=Path)
    parser.add_argument('--runs', type=int, default=30)
    args = parser.parse_args()
    if not 3 <= args.runs <= 10000:
        parser.error('runs must be between 3 and 10000')
    cases = {
        'empty-node': ('node -e ""', 0, 0),
        'log-1MiB': ("node -e 'process.stdout.write(\"x\".repeat(1048576))'", 0, 1048576),
        'command-not-found': ('/missing-ql-benchmark-command', 127, 0),
        'denied-launch': ('exit 99', 125, 0, b'stop\n'),
    }
    report = dict(schema=2, runtime='qinglong-server', sourceCommit=os.environ['QL_RUST_SOURCE_COMMIT'],
                  scope='Supervisor through receipt. CPU includes supervised children. No queue or HTTP.',
                  platform=platform.system(), arch=platform.machine(), runs=args.runs, scenarios=[])
    for name, case in cases.items():
        samples = [measure(args.binary.resolve(), *case) for _ in range(args.runs)]
        times = sorted(s['wallMs'] for s in samples)
        percentiles = (50, 95, 99) if args.runs >= 100 else (50, 95)
        report['scenarios'].append(dict(name=name, samples=samples, **{
            f'p{p}Ms': times[math.ceil(args.runs * p / 100) - 1] for p in percentiles
        }))
    print(json.dumps(report, indent=2))


if __name__ == '__main__':
    main()
