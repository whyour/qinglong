"""Run existing synthetic snapshots against the ELF extracted from the specified image."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess as sp
import tempfile

root = Path(__file__).resolve().parents[1]
p = argparse.ArgumentParser()
p.add_argument('node', type=Path)
p.add_argument('rust', type=Path)
args = p.parse_args()
cli = ['docker', '--context', 'desktop-linux']
node, rust = [json.loads(path.read_text()) for path in [args.node, args.rust]]
if not __debug__ or 'Docker Desktop' not in sp.check_output(
    cli + ['info', '--format', '{{.OperatingSystem}}'], text=True
):
    p.error('requires local Docker Desktop and assertions')
assert sp.check_output(
    cli + ['context', 'inspect', 'desktop-linux', '-f', '{{.Endpoints.docker.Host}}'], text=True
).startswith('unix://')
assert node['role'] == 'node' and rust['role'] != 'node' and node['platform'] == rust['platform']
platform = ['--pull=never', '--platform', node['platform'], '--network', 'none']
with tempfile.TemporaryDirectory() as tmp:
    binary = Path(tmp) / 'panel'
    cid = sp.check_output(cli + ['create', *platform, rust['image']], text=True).strip()
    try:
        sp.run(cli + ['cp', '-L', cid + ':/ql/bin/qinglong-runtime-shadow', binary], check=True)
    finally:
        sp.run(cli + ['rm', '-v', cid], stdout=sp.DEVNULL, check=True)
    assert hashlib.sha256(binary.read_bytes()).hexdigest() == rust['binarySha256']
    command = [
        *cli,
        'run',
        '--rm',
        *platform,
        '--cpus',
        '1',
        '--memory',
        '1g',
        '--memory-swap',
        '1g',
        '-v',
        f'{root}/tests/contracts/migration-contract.cjs:/accept/tests/contracts/migration-contract.cjs:ro',
        '-v',
        f'{root}/src/db/sql/panel_schema.sql:/accept/src/db/sql/panel_schema.sql:ro',
        '-v',
        f'{root.parent}/shell/api.sh:/shell/api.sh:ro',
        '-v',
        f'{binary}:/accept/panel:ro',
        '-e',
        'QL_PANEL_BASELINE_ROOT=/ql',
        '-e',
        'QL_SHADOW_BIN=/accept/panel',
        '-e',
        'TS_NODE_PROJECT=/ql/back/tsconfig.json',
        '-e',
        'NO_PROXY=*',
        '-e',
        'no_proxy=*',
        '-e',
        'NODE_PATH=/usr/local/lib/node_modules:/ql/node_modules',
        '--entrypoint',
        'node',
        node['image'],
        '-r',
        'ts-node/register/transpile-only',
        '--test',
        '--test-reporter=tap',
        '/accept/tests/contracts/migration-contract.cjs',
    ]
    raise SystemExit(sp.run(command).returncode)
