"""Assemble from an existing immutable image. Never pull or run an installer."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess as sp
import tarfile
import tempfile
import uuid

p = argparse.ArgumentParser()
p.add_argument('--base', required=True)
p.add_argument('--source', type=Path, required=True, help='clean git archive of revision')
p.add_argument('--revision', required=True)
p.add_argument('--ui', type=Path, required=True, help='built develop static/dist')
p.add_argument('--ui-revision', required=True)
p.add_argument('--role', choices=['node', 'rust', 'historical'], required=True)
p.add_argument('--binary', type=Path)
p.add_argument('--sha256')
p.add_argument('--record', type=Path, required=True)
args = p.parse_args()
cli = ['docker', '--context', 'desktop-linux']


def docker(*cmd):
    return sp.check_output([*cli, *cmd], text=True).strip()


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def paths():
    common = [
        'shell',
        'sample',
        'tsconfig.json',
        'version.yaml',
        'package.json',
        'pnpm-lock.yaml',
        'LICENSE',
        'cli/src/internal/maintenance',
    ]
    if args.role == 'node':
        return common + ['back', 'static/build', 'ecosystem.config.js']
    if args.role == 'historical':
        # The old supervisor uses a TS reporter on abnormal parent death.
        return common + ['back']
    return common


def keep(name):
    name = name.removeprefix('./').strip('/')
    if name in ('etc/hosts', 'etc/hostname', 'etc/resolv.conf', '.dockerenv'):
        return False
    if name.startswith('ql/'):
        return name.startswith('ql/python-base/') or (
            args.role != 'rust' and name.startswith('ql/node_modules/')
        )
    if args.role != 'node' and (
        name.startswith('usr/local/lib/node_modules/pm2/') or name.startswith('usr/local/bin/pm2')
    ):
        return False
    return True


def project_file(member):
    if member.name.endswith('.map'):
        return None
    member.mtime = member.uid = member.gid = 0
    member.uname = member.gname = ''
    member.pax_headers = {}
    if member.name.endswith('/qinglong-runtime-shadow'):
        member.mode = 0o755
    return member


if not __debug__:
    p.error('assertions required')
if not re.fullmatch('sha256:[0-9a-f]{64}', args.base):
    p.error('use the full cached base ID')
if not all(re.fullmatch('[0-9a-f]{40}', v) for v in [args.revision, args.ui_revision]):
    p.error('use complete Git revisions')
if args.record.exists() or not (args.ui / 'index.html').is_file():
    p.error('provide a fresh record path and the compiled UI')
if 'Docker Desktop' not in docker('info', '--format', '{{.OperatingSystem}}'):
    p.error('Docker Desktop is required')
if not docker('context', 'inspect', 'desktop-linux', '-f', '{{.Endpoints.docker.Host}}').startswith(
    'unix://'
):
    p.error('local Desktop socket required')
base = json.loads(docker('image', 'inspect', args.base))[0]
platform = base['Os'] + '/' + base['Architecture']
if args.role == 'node' and (args.binary or args.sha256):
    p.error('the baseline must not include Rust')
if args.role != 'node':
    if (
        not args.binary
        or not args.binary.is_file()
        or not args.sha256
        or digest(args.binary) != args.sha256
    ):
        p.error('missing or mismatched Rust binary')
    result = docker(
        'run',
        '--rm',
        '--pull=never',
        '--platform',
        platform,
        '--network',
        'none',
        '--entrypoint',
        '/probe',
        '-v',
        f'{args.binary.resolve()}:/probe:ro',
        args.base,
        '--upgrade-probe',
    )
    if json.loads(result)['sourceCommit'] != args.revision:
        p.error('binary is from another revision')
for name in paths():
    if not (args.source / name).exists():
        p.error('missing ' + name)
ident = 'ql-check-' + uuid.uuid4().hex[:12]
changes = [
    'WORKDIR /ql',
    'ENTRYPOINT ["/bin/bash","/ql/docker/docker-entrypoint.sh"]',
    'EXPOSE 5700',
    'VOLUME ["/ql/data"]',
    'LABEL ql.acceptance=' + ident,
    'LABEL org.opencontainers.image.revision=' + args.revision,
    'LABEL ql.ui.revision=' + args.ui_revision,
    'LABEL ql.role=' + args.role,
]
for item in base['Config']['Env']:
    if (
        item.split('=')[0]
        in (
            'PATH LANG QL_USER QL_HOME QL_DIR QL_BRANCH QL_CONTAINER HOME '
            'PNPM_HOME PYTHON_HOME PYTHONUSERBASE NODE_PATH PIP_CACHE_DIR '
            'PYTHONPATH SHELL'
        ).split()
    ):
        changes.append('ENV ' + item)
changes.extend(['ENV NODE_ENV=production', 'ENV QL_SCHEDULER=node'])
if args.role != 'node':
    changes.extend(['ENV QL_RUST_PANEL=1', 'ENV QL_RUST_BIN=/ql/bin/qinglong-runtime-shadow'])
with tempfile.TemporaryDirectory() as td:
    tree = Path(td) / 'root.tar'
    assets = {}
    if args.role == 'rust':
        # Native login IP lookups and SMTP presets need these three data files,
        # not the rest of the Node service dependency tree.
        for name in (
            'ip2region/data/ip2region.db',
            'ip2region/data/ipv6wry.db',
            'nodemailer/dist/well-known/services.json',
        ):
            dest = Path(td) / Path(name).name
            with dest.open('xb') as output:
                sp.run(
                    [
                        *cli,
                        'run',
                        '--pull=never',
                        '--rm',
                        '--platform',
                        platform,
                        '--network',
                        'none',
                        '--entrypoint',
                        'cat',
                        args.base,
                        '/ql/node_modules/' + name,
                    ],
                    stdout=output,
                    check=True,
                )
            if not dest.stat().st_size:
                p.error('missing runtime data ' + name)
            assets[name] = dest
    cid = docker(
        'create',
        '--platform',
        platform,
        '--pull=never',
        '--network',
        'none',
        '--name',
        ident,
        args.base,
    )
    try:
        sp.run([*cli, 'export', '-o', tree, cid], check=True)
    finally:
        docker('rm', '-v', cid)
    cmd = [*cli, 'image', 'import', '--platform', platform]
    for change in changes:
        cmd.extend(['--change', change])
    with sp.Popen([*cmd, '-', 'ql-accept:' + ident], stdin=sp.PIPE, stdout=sp.PIPE) as proc:
        with proc.stdin, tarfile.open(tree) as src, tarfile.open(
            fileobj=proc.stdin, mode='w|'
        ) as dst:
            for obj in src:
                if keep(obj.name):
                    dst.addfile(obj, src.extractfile(obj) if obj.isfile() else None)
            for name, file in assets.items():
                dst.add(file, arcname='ql/node_modules/' + name, filter=project_file)
            for name in paths():
                dst.add(args.source / name, arcname='ql/' + name, filter=project_file)
            # Archives of earlier releases still use the original source layout.
            recipes = args.source / 'deploy/docker'
            if not recipes.is_dir():
                recipes = args.source / 'docker'
            dst.add(recipes / 'docker-entrypoint.sh', arcname='ql/docker/docker-entrypoint.sh', filter=project_file)
            if args.role == 'rust':
                dst.add(recipes / 'runtime', arcname='ql/shell', filter=project_file)
            dst.add(args.source / '.env.example', arcname='ql/.env', filter=project_file)
            dst.add(args.ui, arcname='ql/static/dist', filter=project_file)
            if args.binary:
                dst.add(args.binary, arcname='ql/bin/qinglong-runtime-shadow', filter=project_file)
        image = proc.stdout.read().decode().strip()
        if proc.wait():
            raise SystemExit('image import failed')
built = json.loads(docker('image', 'inspect', image))[0]
metadata = dict(
    base=args.base,
    platform=platform,
    revision=args.revision,
    role=args.role,
    ui=args.ui_revision,
    indexSha256=digest(args.ui / 'index.html'),
    binarySha256=args.sha256,
    image=built['Id'],
    tag='ql-accept:' + ident,
    bytes=built['Size'],
)
if args.role == 'rust':
    recipe = args.source / 'server/Dockerfile.health'
    tag = 'ql-local:rust-' + args.revision[:10] + '-' + ident[-8:]
    sp.run(
        [*cli, 'build', '--pull=false', '--network=none', '--platform', platform,
        '--build-arg', 'PANEL_IMAGE=' + metadata['tag'], '-t', tag,
        '-'],
        input=recipe.read_bytes(), check=True, stdout=sp.DEVNULL,
    )
    final = json.loads(docker('image', 'inspect', tag))[0]
    assert final['RootFS']['Layers'] == built['RootFS']['Layers']
    assert final['Config']['Entrypoint'] == built['Config']['Entrypoint']
    assert final['Config']['Env'] == built['Config']['Env']
    check = final['Config']['Healthcheck']
    assert check['Test'] == ['CMD', '/ql/bin/qinglong-runtime-shadow', '--healthcheck']
    assert check['Interval'] == 30 * 10**9 and check['Retries'] == 3
    metadata.update(
        sourceImage=image, sourceTag=metadata['tag'], healthcheck=check,
        tag=tag, image=final['Id'], bytes=final['Size'],
    )
args.record.write_text(json.dumps(metadata, indent=2) + '\n')
print(json.dumps(metadata))
