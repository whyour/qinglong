#!/usr/bin/env python3
"""Run the actual target ELF twice in an isolated, network-less test container."""
import hashlib
import json
import os
from pathlib import Path
import secrets
import select
import shutil
import sqlite3
import subprocess
import tempfile
import time
from urllib.request import Request, urlopen

assert Path('/.dockerenv').exists()
assert os.environ['QL_MATRIX_DISPOSABLE'] == '1'
record = json.loads(Path('/target.json').read_text())
assert record['ran'] and record['linked']
assert hashlib.sha256(Path('/native').read_bytes()).hexdigest() == record['sha256']
runner = record['runner'][:]
if '-L' in runner:
    runner[runner.index('-L') + 1] = '/sysroots/' + Path(runner[runner.index('-L') + 1]).name
if runner:
    runner[0] = '/qemu'
payload = Path('/payload')
if payload.is_dir():
    assert record['profile'] == 'release'
    probe = json.loads(subprocess.check_output([*runner, '/native', '--upgrade-probe'], timeout=90))
    assert probe == record['--upgrade-probe']
    assets = json.loads((payload / 'static/build-info.json').read_text())
    assert assets['files']['build/qinglong-runtime-shadow'] == record['sha256']
    assert assets['sourceCommit'] == record['commit']
db_user = 'testmatrix'
password = secrets.token_hex(16)
token = None
instance = None


def request(route, body=None, method='GET'):
    req = Request(base + 'api/' + route, method=method, headers={
        'Content-Type': 'application/json', 'x-platform': 'desktop',
        **({'Authorization': 'Bearer ' + token} if token else {})},
        data=json.dumps(body).encode() if body is not None else None)
    with urlopen(req, timeout=300 if runner else 45) as response:
        payload = json.load(response)
    assert payload['code'] == 200, (route, payload['code'])
    return payload.get('data')


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    data = root / 'data'
    db = data / 'db/database.sqlite'
    for sub in ['static/dist', '.tmp', 'data/config/.rust-scheduler', 'data/db']:
        (root / sub).mkdir(parents=True)
    for relative in ['shell/cron-command.py', 'back/shared/managedExit.cjs']:
        (root / relative).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(Path('/sources') / relative, root / relative)
    if payload.is_dir():
        shutil.copyfile(payload / 'static/dist/index.html', root / 'static/dist/index.html')
    else:
        (root / 'static/dist/index.html').write_text('panel-ready')
    (data / 'config/config.sh').touch()
    (root / 'version.yaml').write_text('version: 2.25.0-rc.8\n')
    env = dict(QL_RUST_PANEL='1', QL_RUST_STARTUP='1', QL_RUST_SCHEDULER='native', QL_RUST_CRON_IDS='all',
               QL_RUST_DURABLE='1', QL_RUST_CRON_HANDOFF='standalone', QL_RUST_BOOT_ID=secrets.token_hex(16),
               QL_RUST_BIN='/native', QL_DIR=str(root), QL_DATA_DIR=str(data), JWT_SECRET=secrets.token_hex(48),
               QlBaseUrl='/', TZ='UTC', HOME=tmp, TMPDIR=tmp, PATH='/usr/bin:/bin',
               QL_SCHEDULER='node', BIND_HOST='127.0.0.1')
    for restart in (False, True):
        env['QL_RUST_START_AT'] = str(int(time.time() * 1000))
        proc = subprocess.Popen([*runner, '/native', '--http', str(db), '0'], stdout=subprocess.PIPE,
                                text=True, cwd=tmp, env=env)
        try:
            assert select.select([proc.stdout], [], [], 300 if runner else 90)[0], 'no listening socket'
            address = proc.stdout.readline().strip()
            assert address.startswith('127.0.0.1:'), (address, proc.poll())
            base = 'http://' + address + '/'
            if payload.is_dir():
                with urlopen(base, timeout=45) as response:
                    assert hashlib.sha256(response.read()).hexdigest() == assets['files']['dist/index.html']
            for attempt in range(50):
                health = request('health')
                if health['status'] == 'ok' and health['services']['grpc']:
                    break
                time.sleep(.2)
            assert health['status'] == 'ok' and health['services']['grpc']
            build = health['build']
            assert build['sourceCommit'] == record['commit'] and build['instanceId'] != instance
            instance = build['instanceId']
            if not restart:
                credentials = {'username': db_user, 'password': password}
                request('user/init', credentials, 'PUT')
                token = request('user/login', credentials, 'POST')['token']
                request('system/config/panel-title', {'panelTitle': 'matrix'}, 'PUT')
            assert request('user')['username'] == db_user
            assert request('system/config')['info']['panelTitle'] == 'matrix'
            assert request('crons/views')
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=20)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
        assert proc.returncode == 0, proc.returncode
    with sqlite3.connect(db) as con:
        assert con.execute('PRAGMA integrity_check').fetchone() == ('ok',)
print(json.dumps(dict(target=record['target'], commit=record['commit'], http=True, archive=payload.is_dir(), scheduler=True,
                      login=True, config=True, sessionAfterRestart=True, sqliteIntegrity=True)))
