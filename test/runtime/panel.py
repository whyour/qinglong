"""Exercise the actual Linux server against a new disposable database."""
import contextlib
import http.client
import json
import os
from pathlib import Path
import secrets
import selectors
import subprocess
import sys
import tempfile
import time


@contextlib.contextmanager
def panel(root, key):
    binary = Path(sys.argv[1]).resolve()
    data = root / 'data'
    env = dict(PATH=os.environ['PATH'], HOME=str(root), TZ='UTC',
               QL_DIR=str(root), QL_DATA_DIR=str(data), BIND_HOST='127.0.0.1',
               QL_RUST_BIN=str(binary), QL_RUST_PANEL='1', QL_SCHEDULER='node',
               QL_RUST_BOOT_ID=secrets.token_hex(12), QL_RUST_START_AT=str(time.time_ns() // 1_000_000),
               PYTHON_HOME=str(data / 'dep_cache/python3.12'), JWT_SECRET=key)
    with subprocess.Popen([binary, '--http', data / 'db/database.sqlite', '0'],
                          cwd=root, env=env, stdout=subprocess.PIPE, text=True) as child:
        try:
            with selectors.DefaultSelector() as reader:
                reader.register(child.stdout, selectors.EVENT_READ)
                if not reader.select(30):
                    raise TimeoutError('server did not start')
                address = child.stdout.readline().strip()
                if not address.startswith('127.0.0.1:'):
                    raise RuntimeError(f'Unexpected HTTP address {address!r}')
            yield int(address.split(':')[1])
        finally:
            child.terminate()
            try:
                child.wait(timeout=20)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()
                raise
            if child.returncode != 0 and sys.exc_info()[0] is None:
                raise RuntimeError(f'Unexpected shutdown {child.returncode}')


def request(port, route, method='GET', body=None, token=None, expected=200):
    with contextlib.closing(http.client.HTTPConnection('127.0.0.1', port, timeout=10)) as conn:
        headers = {'Content-Type': 'application/json', 'X-Platform': 'desktop'}
        if token:
            headers['Authorization'] = 'Bearer ' + token
        conn.request(method, '/api/' + route, None if body is None else json.dumps(body), headers)
        res = conn.getresponse()
        obj = json.loads(res.read())
        if res.status != expected or obj.get('code') != expected:
            raise RuntimeError((route, res.status, obj.get('code')))
        return obj.get('data')


@contextlib.contextmanager
def fixture():
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        for directory in ['static/dist', '.tmp', 'shell/preload', 'data/config/.rust-scheduler', 'data/db', 'data/log', 'data/scripts']:
            (root / directory).mkdir(parents=True)
        (root / 'static/dist/index.html').write_text('<!doctype html>')
        (root / 'version.yaml').write_text('version: 2.25.0\npublishTime: 2026-01-01 00:00:00\n')
        (root / 'data/config/config.sh').touch()
        yield root


def check_cache(port, root, token):
    legacy = root / 'data/dep_cache/python3'
    active = root / 'data/dep_cache/python3.12'
    legacy.mkdir(exist_ok=True)
    (legacy / 'keep').write_bytes(b'legacy')
    policy = dict(runningInstanceRetentionDays=0, cronStatRetentionDays=0,
                  dependenceCacheTypes=['python3'])
    for direct in [True, False]:
        active.mkdir(exist_ok=True)
        (active / 'probe').write_bytes(b'new')
        size = request(port, 'system/storage-retention/preview', 'POST', policy, token)
        assert size['dependenceCacheBytes'] == 3
        if direct:
            request(port, 'system/config/dependence-clean', 'PUT', dict(type='python3'), token)
        else:
            request(port, 'system/storage-retention/cleanup', 'POST',
                    dict(**policy, confirmation='CLEAN'), token)
        assert not active.exists() and (legacy / 'keep').read_bytes() == b'legacy'


def check_system(port, root, panel_token):
    database = root / 'data/db/database.sqlite'
    system = subprocess.check_output([Path(sys.argv[1]).resolve(), '--system-token', database],
                                     cwd=root, text=True).strip()

    def exchange(token, method='GET', limit=None):
        route = '/open/system/config' + ('/cron-concurrency' if method == 'PUT' else '')
        headers = {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json',
                   'X-Platform': 'desktop'}
        body = None if method == 'GET' else json.dumps(dict(cronConcurrency=limit))
        with contextlib.closing(http.client.HTTPConnection('127.0.0.1', port, timeout=10)) as conn:
            conn.request(method, route, body, headers)
            res = conn.getresponse()
            return res.status, json.loads(res.read())

    for identity in (system, panel_token):
        assert exchange(identity, 'PUT', 2)[1]['code'] == 200
        code, result = exchange(identity)
        assert code == 200 and result['data']['info']['cronConcurrency'] == 2
        assert exchange(identity, 'PUT', None)[1]['code'] == 200
    assert exchange('invalid', 'PUT', 3)[0] == 401


def check_volume(root):
    import hashlib
    data = root / 'data'
    files = [data / 'db' / name for name in ('database.sqlite', 'keyv.sqlite')]
    command = [Path(sys.argv[1]).resolve(), '--preflight-volume', data]
    snapshots = [hashlib.sha256(p.read_bytes()).digest() for p in files]
    subprocess.run(command, check=True, cwd=root)
    missing = files[1].rename(files[1].with_suffix('.absent'))
    try:
        result = subprocess.run(command, cwd=root, capture_output=True)
        assert result.returncode == 0 and b'revoking sessions' in result.stderr
        assert not files[1].exists()
        journal = files[1].with_name('keyv.sqlite-journal')
        journal.write_bytes(b'unsettled')
        try:
            result = subprocess.run(command, cwd=root, capture_output=True)
            assert result.returncode and b'unsettled' in result.stderr and not files[1].exists()
        finally:
            journal.unlink()
        files[1].touch()
        result = subprocess.run(command, cwd=root, capture_output=True)
        assert result.returncode and b'invalid db/keyv.sqlite' in result.stderr
    finally:
        missing.rename(files[1])
    assert snapshots == [hashlib.sha256(p.read_bytes()).digest() for p in files]


def main():
    if not __debug__:
        raise RuntimeError('Assertions required')
    with fixture() as root:
        key = secrets.token_hex(32)
        auth = dict(username='isolated', password=secrets.token_hex(16) + 'Ab1')
        with panel(root, key) as port:
            assert not request(port, 'system')['isInitialized']
            request(port, 'user/init', 'PUT', auth)
            request(port, 'envs', expected=401)
            token = request(port, 'user/login', 'POST', auth)['token']
            row = request(port, 'envs', 'POST', [dict(name='SMOKE_VALUE', value='initial')], token)[0]
            request(port, 'envs', 'PUT', dict(id=row['id'], name='SMOKE_VALUE', value='saved'), token)
        with panel(root, key) as port:
            assert request(port, 'system')['isInitialized']
            token = request(port, 'user/login', 'POST', auth)['token']
            assert request(port, f"envs/{row['id']}", token=token)['value'] == 'saved'
            check_cache(port, root, token)
            check_system(port, root, token)
            request(port, 'envs', 'DELETE', [row['id']], token)
            assert all(x['id'] != row['id'] for x in request(port, 'envs', token=token))
        check_volume(root)
    print('Rust startup, auth, environment CRUD, restart and shutdown passed')


if __name__ == '__main__':
    main()
