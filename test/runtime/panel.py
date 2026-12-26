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
               JWT_SECRET=key)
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
            request(port, 'envs', 'DELETE', [row['id']], token)
            assert all(x['id'] != row['id'] for x in request(port, 'envs', token=token))
    print('Rust startup, auth, environment CRUD, restart and shutdown passed')


if __name__ == '__main__':
    main()
