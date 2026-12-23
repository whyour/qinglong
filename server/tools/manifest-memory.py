"""Reproduce the Linux manifest parsing comparison, without starting a panel."""
import hashlib
import json
import os
import subprocess
import tempfile
from pathlib import Path


def measure():
    manifest = Path(__file__).resolve().parents[1] / 'Cargo.toml'
    built = subprocess.run(
        ['cargo', 'test', '--locked', '--offline', '--release', '--no-run',
         '--message-format=json', '--manifest-path', str(manifest)],
        stdout=subprocess.PIPE, text=True, check=True,
    )
    binary, = [
        row['executable'] for row in map(json.loads, built.stdout.splitlines())
        if row.get('executable') and row['profile']['test']
        and row['target']['name'] == 'qinglong_server'
    ]
    with tempfile.TemporaryDirectory() as directory:
        for count in (20000, 180000):
            fixture = Path(directory) / 'manifest.json'
            header = dict(format=2, sourceCommit='b' * 40, lockfileSha256='c' * 64,
                          target={}, nodeMinimum='20.18.1', nodeApi=6)
            with fixture.open('w') as f:
                f.write(json.dumps(header)[:-1] + ',"files":{')
                for i in range(count):
                    if i:
                        f.write(',')
                    f.write('"source/node_modules/.pnpm/fixture@1.0.0/node_modules/fixture/path/'
                            + str(i) + '.js":{"type":"file","mode":420,"sha256":"' + 'a' * 64 + '"}')
                f.write('}}')
            expected = hashlib.sha256(fixture.read_bytes()).hexdigest()
            for trial in range(3):
                for version in ('old', 'new'):
                    env = dict(os.environ, QL_MANIFEST_BENCH=str(fixture))
                    env.pop('QL_MANIFEST_OLD', None)
                    if version == 'old':
                        env['QL_MANIFEST_OLD'] = '1'
                    output = subprocess.check_output(
                        [binary, '--ignored', 'manifest_memory', '--nocapture'],
                        env=env, text=True,
                    )
                    line, = [s for s in output.splitlines() if s.startswith('MANIFEST ')]
                    _, n, digest, ms, label, rss, units = line.split()
                    if (int(n), digest, label, units) != (count, expected, 'VmHWM:', 'kB'):
                        raise ValueError('Inconsistent manifest measurement')
                    print(json.dumps(dict(version=version, trial=trial + 1, entries=count,
                                          bytes=fixture.stat().st_size, sha256=digest,
                                          rssKiB=int(rss), ms=int(ms))), flush=True)


if __name__ == '__main__':
    measure()
