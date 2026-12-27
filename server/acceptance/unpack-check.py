"""Run the exact embedded extraction code in an existing Desktop image, separately from HTTP."""
import argparse
import json
from pathlib import Path
import subprocess as sp

parser = argparse.ArgumentParser()
parser.add_argument('image', type=Path)
parser.add_argument('source', type=Path, help='path to system_archive.rs')
args = parser.parse_args()
source = args.source.read_text()
unpack = source.split('const UNPACK: &str = r#"')[1].split('"#;')[0]
script = r'''
from pathlib import Path
import io, json, subprocess, tempfile, tarfile

def case(name, payload):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp) / 'stage'
        root.mkdir()
        with tarfile.open(root / 'data.tgz', 'x:gz') as tar:
            for filename, kind in payload:
                info = tarfile.TarInfo(filename)
                info.type = kind
                if kind == tarfile.SYMTYPE:
                    info.linkname = 'sample'
                else:
                    info.size = 9
                tar.addfile(info, io.BytesIO(b'synthetic'))
        cmd = ['python3', '-I', '-c', UNPACK, str(root), 'scripts']
        result = subprocess.run(cmd, capture_output=True, text=True)
        value = (root / 'data/scripts/sample')
        accepted = result.returncode == 0 and value.is_file() and value.read_bytes() == b'synthetic'
        return dict(case=name, rc=result.returncode, accepted=accepted, error=result.stderr[-180:],
                    ok=(accepted if name == 'regular' else result.returncode == 1 and 'ValueError' in result.stderr)
                    and not (Path(tmp) / 'escape').exists())

item = ('data/scripts/sample', tarfile.REGTYPE)
runs = [case('regular', [item]), case('duplicate', [item, item]),
        case('outside', [('data/scripts/../../../escape', tarfile.REGTYPE)]),
        case('link', [('data/scripts/linked', tarfile.SYMTYPE)]),
        case('unexpected', [('data/config/example', tarfile.REGTYPE)])]
print(json.dumps(dict(runs=runs, vm=[s for s in Path('/proc/self/status').read_text().splitlines()
                                     if s.startswith('VmSize')], ok=all(x['ok'] for x in runs))))
'''
meta = json.loads(args.image.read_text())
cmd = ['docker', '--context', 'desktop-linux']
assert __debug__ and 'Docker Desktop' in sp.check_output(
    cmd + ['info', '--format', '{{.OperatingSystem}}'], text=True
)
assert sp.check_output(
    cmd + ['context', 'inspect', 'desktop-linux', '-f', '{{.Endpoints.docker.Host}}'], text=True
).startswith('unix://')
data = sp.check_output(
    cmd
    + [
        'run',
        '--rm',
        '--network',
        'none',
        '--cpus',
        '1',
        '--memory',
        '1g',
        '--memory-swap',
        '1g',
        '--pull=never',
        '--platform',
        meta['platform'],
        '--entrypoint',
        'python3',
        meta['image'],
        '-I',
        '-c',
        'UNPACK=' + repr(unpack) + '\n' + script,
    ],
    text=True,
)
print(data.strip())
raise SystemExit(0 if json.loads(data)['ok'] else 1)
