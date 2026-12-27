"""Container-only acceptance against live HTTP, using an empty or newly seeded volume."""
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import http.client
import json
import os
from pathlib import Path
import sqlite3
import sys
import threading
import time

root = Path('/ql/data')
mode = sys.argv[1]
assert Path('/.dockerenv').is_file() and os.environ['QL_ACCEPTANCE']
auth = dict(username='isolated', password=os.environ['QL_TEST_PASS'])
token = ''
res = dict(ok=True)
db_path = root / 'db/database.sqlite'
assert db_path.exists()
db = sqlite3.connect(db_path, timeout=5, isolation_level=None)


def call(route, body=None, method='GET', check=True):
    conn = http.client.HTTPConnection('127.0.0.1', 5700, timeout=15)
    headers = {'Content-Type': 'application/json', 'X-Platform': 'desktop'}
    if token:
        headers['Authorization'] = 'Bearer ' + token
    try:
        conn.request(method, '/api/' + route, None if body is None else json.dumps(body), headers)
        reply = conn.getresponse()
        raw = reply.read()
        try:
            obj = json.loads(raw)
        except ValueError:
            obj = {}
        pair = str(reply.status) + '/' + str(obj.get('code'))
        if not check:
            return pair, obj
        assert pair == '200/200', (route, pair)
        return obj.get('data')
    finally:
        conn.close()


def until(fn, limit):
    end = time.monotonic() + limit
    while time.monotonic() < end:
        if fn():
            return True
        time.sleep(0.15)
    return False


def burst(n, hold):
    barrier = threading.Barrier(n + 1, timeout=15)

    def client():
        barrier.wait()
        start = time.monotonic()
        try:
            status, body = call('crons?page=1&size=10', check=False)
            if status == '200/200' and not isinstance(body['data']['data'], list):
                status = 'invalid-list'
        except Exception as error:
            status = type(error).__name__
        return status, round((time.monotonic() - start) * 1000)

    with ThreadPoolExecutor(n) as pool:
        pending = [pool.submit(client) for _ in range(n)]
        try:
            if hold:
                db.execute('BEGIN EXCLUSIVE')
            barrier.wait()
            started = time.monotonic()
            if hold:
                time.sleep(hold)
        finally:
            db.rollback()
        held = round(1000 * (time.monotonic() - started))
        stats = [f.result() for f in pending]
    delays = sorted(ms for _, ms in stats)
    return dict(
        count=n,
        heldMs=held,
        statuses=Counter(k for k, _ in stats),
        p50Ms=delays[n // 2],
        maxMs=max(delays),
    )


def make(key, command):
    return call('crons', dict(name=key, command=command, schedule='0 0 1 1 *'), 'POST')['id']


def queue():
    call('system/config/cron-concurrency', {'cronConcurrency': 2}, 'PUT')
    (root / 'scripts/hold.sh').write_text(
        """#!/bin/sh
echo "start $1" >> /tmp/events
until test -e /tmp/release; do sleep .1; done
echo "end $1" >> /tmp/events
"""
    )
    ids = [make('hold-' + str(i), 'bash /ql/data/scripts/hold.sh ' + str(i)) for i in range(9)]
    events = Path('/tmp/events')

    def markers():
        return events.read_text().splitlines() if events.exists() else []

    def settled():
        rows = call('crons?page=1&size=20')['data']
        return len(rows) == len(ids) and all(row['status'] == 1 for row in rows)

    result = {}
    try:
        result['submit'] = call('crons/run', ids[:8], 'PUT', False)[0]
        until(lambda: len(markers()) >= 2, 15)
        time.sleep(0.5)
        result['beforeRelease'] = markers()
        if result['beforeRelease']:
            idx = int(result['beforeRelease'][0].split()[1])
            result['duplicateWhileRunning'] = call('crons/run', [ids[idx]], 'PUT', False)[0]
        time.sleep(0.6)
        result['beforeReleaseAfterRepeat'] = markers()
    finally:
        Path('/tmp/release').touch()
    result['drained'] = until(lambda: len(markers()) >= 16 and settled(), 30)
    result['afterSubmit'] = call('crons/run', [ids[8]], 'PUT', False)[0]
    result['recovered'] = until(lambda: 'end 8' in markers() and settled(), 15)
    result['events'] = markers()
    active = peak = 0
    for item in markers():
        active += 1 if item.startswith('start ') else -1
        peak = max(peak, active)
    result['peak'] = peak
    result['once'] = Counter(markers()) == Counter(
        f'{kind} {i}' for kind in ['start', 'end'] for i in range(9)
    )
    result['ok'] = all(
        [
            result['once'],
            peak == 2,
            result['drained'],
            result['recovered'],
            len(result['beforeReleaseAfterRepeat']) == 2,
            len(result['beforeRelease']) == 2,
            result['submit'] == result['afterSubmit'] == '200/200',
        ]
    )
    return result


def diagnostics():
    global token
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

    received = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
            received.append((self.path, body))
            self.send_response(500 if self.path == '/reject' else 200)
            self.end_headers()
            self.wfile.write(b'{}')

    server = ThreadingHTTPServer(('127.0.0.1', 18083), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    res['delivery'] = []
    row = "SELECT id,info FROM Auths WHERE type='notifyLog' ORDER BY id DESC LIMIT 1"

    def last():
        return db.execute(row).fetchone() or (0, '{}')

    try:
        for path in ['/login', '/reject']:
            info = dict(
                type='webhook',
                webhookMethod='POST',
                webhookContentType='application/json',
                webhookUrl='http://127.0.0.1:18083' + path,
                webhookBody='title:$title\nmessage:$content',
            )
            assert (
                db.execute(
                    "UPDATE Auths SET info=? WHERE type='notification'", (json.dumps(info),)
                ).rowcount
                == 1
            )
            for good in [False, True]:
                start = last()[0]
                received.clear()
                data = auth if good else {**auth, 'password': 'bad'}
                status, body = call('user/login', data, 'POST', False)
                assert until(lambda: last()[0] > start, 8)
                audit = json.loads(last()[1])
                matched = (
                    len(received) == 1
                    and received[0][0] == path
                    and received[0][1] == dict(title=audit['title'], message=audit['content'])
                )
                res['delivery'].append(
                    dict(
                        http=500 if path == '/reject' else 200,
                        validPassword=good,
                        login=status,
                        matched=matched,
                        audit=audit.get('status'),
                    )
                )
                res['ok'] &= (
                    matched
                    and audit['status'] == int(path == '/reject')
                    and status == ('200/200' if good else '200/400')
                )
                if good:
                    token = body['data']['token']
    finally:
        server.shutdown()
        server.server_close()
    before = call('system/update-status')
    assert before['status'] == 'idle' and not list(Path('/ql/.tmp').glob('upgrade-ready-*.json'))
    status = call('system/reload', dict(type='system'), 'PUT', False)[0]
    after = call('system/update-status')
    error = str(after.get('error', ''))
    res['upgrade'] = dict(
        before=before['status'],
        reload=status,
        state=after['status'],
        phase=after.get('phase'),
        enoent='ENOENT' in error,
        readyPath='upgrade-ready-' in error,
        service=call('user', check=False)[0],
    )
    res['ok'] &= (
        status == '200/400'
        and res['upgrade']['service'] == '200/200'
        and after['status'] == 'failed'
        and after.get('phase') == 'verifying'
    )


def healthy():
    status, message = call('health', check=False)
    data = message.get('data') or {}
    return (
        status == '200/200'
        and data.get('status') == 'ok'
        and data.get('services', {}).get('grpc')
        and all(data['services'].values())
    )


def main():
    global token
    if mode in ['pressure', 'seed', 'diagnostics']:
        assert not call('system')['isInitialized']
        call('user/init', auth, 'PUT')
    if mode in ['migrate', 'restart']:
        assert (root / 'scope').read_text() == os.environ['QL_ACCEPTANCE']
        token = (root / 'session').read_text()
        res['retainedSession'] = call('user', check=False)[0]
        token = ''
    token = call('user/login', auth, 'POST')['token']
    res['authenticated'] = call('user')['username'] == auth['username']
    assert res['authenticated']
    res['healthy'] = until(healthy, 12)
    res['ok'] &= res['healthy']
    if mode == 'diagnostics':
        return diagnostics()
    if mode == 'seed':
        (root / 'scope').write_text(os.environ['QL_ACCEPTANCE'])
        (root / 'scripts/synthetic.js').write_text('console.log("SYNTHETIC")\n')
        make('synthetic', 'task synthetic.js')
        call('envs', [dict(name='SYNTHETIC', value='retained', remarks='test')], 'POST')
        call('system/config/panel-title', {'panelTitle': 'Synthetic'}, 'PUT')
    if mode != 'pressure':
        (root / 'session').write_text(token)
        res['title'] = call('system/config')['info']['panelTitle']
        rows = call('crons?page=1&size=10')['data']
        res['tasks'] = [row['command'] for row in rows]
        envs = call('envs')
        if isinstance(envs, dict):
            envs = envs['data']
        res['env'] = sum(1 for e in envs if e['name'] == 'SYNTHETIC' and e['value'] == 'retained')
        res['script'] = (root / 'scripts/synthetic.js').read_text() == 'console.log("SYNTHETIC")\n'
        res['ok'] &= (
            res['title'] == 'Synthetic'
            and res['tasks'] == ['task synthetic.js']
            and res['env'] == 1
            and res['script']
            and res.get('retainedSession', '200/200') == '200/200'
        )
        return
    res['journal'] = db.execute('PRAGMA journal_mode').fetchone()[0]
    assert res['journal'] in ['truncate', 'delete', 'persist']
    res['locks'] = []
    for n, hold in [
        (48, 0.65),
        (16, 2.45),
        (80, 0.65),
        (16, 4.0),
        (128, 0.7),
        (160, 0.7),
        (16, 5.8),
    ]:
        event = dict(locked=burst(n, hold), recovery=burst(16, 0))
        event['healthy'] = until(healthy, 10)
        res['ok'] &= event['healthy']
        res['locks'].append(event)
        res['ok'] &= event['recovery']['statuses'] == {'200/200': 16}
        if event['locked']['statuses'] != {'200/200': n}:
            res['ok'] = False
    res['queue'] = queue()
    res['queue']['healthy'] = until(healthy, 10)
    res['ok'] &= res['queue']['ok'] and res['queue']['healthy']
    assert not list(Path('/ql').glob('.tmp/upgrade-ready-*.json'))
    status, reply = call('system/reload', dict(type='system'), 'PUT', False)
    res['missingUpgrade'] = dict(
        status=status, enoent='ENOENT' in str(reply), after=call('user', check=False)[0]
    )
    res['ok'] &= status in ['200/400', '400/400'] and res['missingUpgrade']['after'] == '200/200'


try:
    main()
except Exception as error:
    import traceback

    res.update(
        ok=False,
        failure=type(error).__name__,
        line=traceback.extract_tb(error.__traceback__)[-1].lineno,
        detail=str(error)[:120] if isinstance(error, AssertionError) else '',
    )
finally:
    db.rollback()
    res['integrity'] = db.execute('PRAGMA integrity_check').fetchone()[0]
    res['foreignKeyErrors'] = len(db.execute('PRAGMA foreign_key_check').fetchall())
    res['ok'] &= res['integrity'] == 'ok' and not res['foreignKeyErrors']
    db.close()
    print(json.dumps(res))
