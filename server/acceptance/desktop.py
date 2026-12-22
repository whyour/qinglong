"""Run one acceptance phase in disposable, network-disabled Docker Desktop containers."""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import secrets
import subprocess as sp
import sys
import time

root = Path(__file__).resolve().parent
cli = ['docker', '--context', 'desktop-linux']
p = argparse.ArgumentParser()
p.add_argument('phase', choices=['browser', 'pressure', 'migration', 'diagnostics'])
p.add_argument('image', type=Path)
p.add_argument('out', type=Path)
p.add_argument('--baseline', type=Path)
args = p.parse_args()
out = args.out.resolve()
out.mkdir(parents=True, exist_ok=False)
label = 'ql-accept-' + secrets.token_hex(8)
secret = secrets.token_hex(32)
account = secrets.token_hex(12) + 'Ab1'
results = []


def docker(*args, data=None):
    return sp.check_output([*cli, *args], text=True, input=data).strip()


def save():
    (out / 'desktop.json').write_text(json.dumps(results, indent=2) + '\n')


@contextmanager
def container(record, volume=None):
    meta = json.loads(record.read_text())
    image = meta['image']
    spec = json.loads(docker('image', 'inspect', image))[0]
    labels = spec['Config']['Labels']
    assert spec['Id'] == image and labels['ql.role'] == meta['role']
    assert labels['org.opencontainers.image.revision'] == meta['revision']
    assert (
        spec['Size'] == meta['bytes']
        and spec['Os'] + '/' + spec['Architecture'] == meta['platform']
    )
    assert labels['ql.ui.revision'] == meta['ui']
    assert '/ql/data' in spec['Config']['Volumes']
    env = dict(
        QL_ACCEPTANCE=label,
        JWT_SECRET=secret,
        TZ='UTC',
        PIP_NO_INDEX='1',
        BIND_HOST='0.0.0.0',
        BIND_HOST_GRPC='127.0.0.1',
        npm_config_offline='true',
        NO_PROXY='*',
        no_proxy='*',
    )
    for key in ['HTTP_PROXY', 'HTTPS_PROXY', 'ALL_PROXY', 'FTP_PROXY']:
        env[key] = env[key.lower()] = ''
    started = time.monotonic()
    cid = docker(
        'run',
        '--pull=never',
        '--platform',
        meta['platform'],
        '-d',
        '--network',
        'none',
        '--label',
        'ql.run=' + label,
        '--cpus=1',
        '--memory=1024m',
        '--memory-swap=1024m',
        *(['-v', volume + ':/ql/data'] if volume else []),
        *(v for k, val in env.items() for v in ('-e', k + '=' + val)),
        image
    )
    entry = dict(meta, cid=cid, phase=args.phase, desktop=desktop, run=label)
    results.append(entry)
    try:
        state = json.loads(docker('inspect', cid))[0]
        cfg = state['HostConfig']
        assert state['Image'] == image and cfg['NetworkMode'] == 'none'
        entry['limits'] = [cfg[k] for k in ['NanoCpus', 'Memory', 'MemorySwap']]
        assert entry['limits'] == [10**9, 2**30, 2**30]
        assert len(state['Mounts']) == 1
        assert all(
            m['Type'] == 'volume' and m['Destination'] == '/ql/data' for m in state['Mounts']
        )
        entry['volume'] = state['Mounts'][0]['Name']
        if volume:
            assert entry['volume'] == volume
        docker(
            'exec',
            cid,
            'sh',
            '-ec',
            'for i in $(seq 1 120); do curl -fs --noproxy "*" --max-time 1 '
            'http://127.0.0.1:5700/api/system | grep -q "isInitialized" && exit 0; sleep .5; done; exit 1',
        )
        entry['readyIncludingDockerMs'] = round(1000 * (time.monotonic() - started))
        entry['initialProcesses'] = [
            s.split(None, 1)[1] for s in docker('top', cid, '-eo', 'pid,comm').splitlines()[1:]
        ]
        save()
        yield cid
        entry['finalProcesses'] = [
            s.split(None, 1)[1] for s in docker('top', cid, '-eo', 'pid,comm').splitlines()[1:]
        ]
        if meta['role'] != 'node':
            for procs in [entry['initialProcesses'], entry['finalProcesses']]:
                assert any('qinglong-runtim' in s for s in procs)
                assert not any(s.strip().lower().startswith(('pm2', 'node')) for s in procs)
    finally:
        try:
            logs = sp.run([*cli, 'logs', cid], capture_output=True, text=True)
            lines = (logs.stdout + logs.stderr).splitlines()
            if args.phase in ['diagnostics', 'browser']:
                trace = docker(
                    'exec',
                    cid,
                    'sh',
                    '-c',
                    'grep -hrE "AssertionError|Webhook HTTP|NotificationService[.]|upgrade-ready-|[i]njected_500|Body is unusable" '
                    '/ql/data/syslog /ql/data/log /home/qinglong/.pm2/logs 2>/dev/null | head -30',
                )
                lines.extend(trace.splitlines())
            entry['diagnostics'] = [
                s[:220]
                for s in lines
                if any(
                    k in s
                    for k in [
                        'ENOENT',
                        'Webhook HTTP',
                        'AssertionError',
                        'NotificationService.',
                        'injected_500',
                        'Body is unusable',
                        'Cannot find module',
                        'SQLITE_BUSY',
                    ]
                )
                and not any(
                    k in s.lower() for k in ['secret', 'password', 'token', 'authorization']
                )
            ][:24]
            entry['assertionError'] = any('AssertionError' in s for s in lines)
            entry['oom'] = docker('inspect', '-f', '{{.State.OOMKilled}}', cid)
        finally:
            try:
                if args.phase == 'migration':
                    docker('stop', '-t', '5', cid)
            finally:
                docker('rm', '-fv', cid)
            entry['removed'] = True
            if not volume and 'volume' in entry:
                assert (
                    entry['volume']
                    not in docker(
                        'volume', 'ls', '-q', '--filter', 'name=' + entry['volume']
                    ).splitlines()
                )
                entry['volumeRemoved'] = True
            save()


def probe(cid, script, mode):
    result = docker(
        'exec',
        '-i',
        '-e',
        'QL_TEST_PASS=' + account,
        cid,
        'python3',
        '-',
        mode,
        data=(root / script).read_text(),
    )
    obj = json.loads(result)
    (out / (mode + '.json')).write_text(json.dumps(obj, indent=2) + '\n')
    print(result, flush=True)
    return obj['ok']


def browser(cid):
    docker('exec', '-d', cid, 'python3', '-c', (root / 'fixture.py').read_text())
    docker(
        'exec',
        cid,
        'sh',
        '-ec',
        'for i in $(seq 1 20); do curl -fs --noproxy "*" '
        'http://127.0.0.1:18083/gate/check && exit 0; sleep .5; done; exit 1',
    )
    proc = sp.Popen([sys.executable, root / 'relay.py', cid], stdout=sp.PIPE, text=True)
    try:
        port = int(proc.stdout.readline())
        return (
            sp.run(
                ['node', root / 'browser.cjs', cid, str(port), out],
                env={**os.environ, 'QL_TEST_PASS': account, 'QL_ACCEPTANCE': label},
                timeout=480,
            ).returncode
            == 0
        )
    finally:
        proc.terminate()
        proc.wait()


if not __debug__:
    p.error('assertions required')
desktop = docker('info', '--format', '{{.OperatingSystem}} {{.Architecture}} {{.ServerVersion}}')
assert 'Docker Desktop' in desktop
assert docker('context', 'inspect', 'desktop-linux', '-f', '{{.Endpoints.docker.Host}}').startswith(
    'unix://'
)
if args.phase == 'migration':
    assert args.baseline and json.loads(args.baseline.read_text())['role'] == 'node'
    assert json.loads(args.image.read_text())['role'] != 'node'
    assert label not in docker('volume', 'ls', '-q').splitlines()
    volume = docker('volume', 'create', '--label', 'ql.run=' + label, label)
    try:
        with container(args.baseline, volume) as cid:
            ok = probe(cid, 'probe.py', 'seed')
            if not ok:
                raise SystemExit('failed to seed migration')
        for phase in ['migrate', 'restart']:
            with container(args.image, volume) as cid:
                ok = probe(cid, 'probe.py', phase) and ok
    finally:
        if docker('volume', 'inspect', '-f', '{{index .Labels "ql.run"}}', volume) == label:
            docker('volume', 'rm', volume)
            for item in results:
                item['volumeRemoved'] = True
            save()
else:
    with container(args.image) as cid:
        ok = browser(cid) if args.phase == 'browser' else probe(cid, 'probe.py', args.phase)
ok &= all(not item['assertionError'] and item['oom'] == 'false' for item in results)
(out / 'result.json').write_text(json.dumps(dict(phase=args.phase, passed=ok)) + '\n')
sys.exit(0 if ok else 1)
