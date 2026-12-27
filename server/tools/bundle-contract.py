"""Run only from standalone-bundle.sh in a disposable panel container."""
import functools
import gzip
import hashlib
import http.server
import http.client
import multiprocessing
import json
import os
import re
import secrets
import shutil
import sqlite3
import sys
import threading
import time
from pathlib import Path
from urllib.error import URLError
from urllib.request import Request, urlopen

phase, mem = sys.argv[1:]
legacy = os.environ.get('QL_TEST_LEGACY_RECEIPT') == '1'
native_only = os.environ.get('QL_TEST_NATIVE_ONLY') in ('blocked', 'absent')
absent = os.environ.get('QL_TEST_NATIVE_ONLY') == 'absent'
assert not (legacy and native_only)
root = Path('/ql')
data = root / 'data'
packages = Path('/packages')
index = data / 'index'
api = 'http://127.0.0.1:5700/panel/'
assert __debug__ and Path('/.dockerenv').is_file() and os.environ['QL_RUST_PANEL'] == '1'
assert int(Path('/sys/fs/cgroup/memory.max').read_text()) == int(mem) * 1048576
records = json.loads((packages / 'records.json').read_text())
token = None


def bundle_request(route, body=None, expected=200):
    method = 'GET' if body is None else 'POST' if route in ('user/login', 'crons') else 'PUT'
    headers = {'Content-Type': 'application/json'}
    if token:
        headers['Authorization'] = 'Bearer ' + token
    req = Request(api + 'api/' + route, method=method, headers=headers,
                  data=None if body is None else json.dumps(body).encode())
    with urlopen(req, timeout=12) as response:
        result = json.load(response)
    assert result['code'] == expected, (route, result['code'], expected)
    return result.get('data')


def bundle_wait(probe, timeout=360):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            result = probe()
            if result:
                return result
        except (ConnectionError, URLError, TimeoutError):
            pass
        time.sleep(0.35)
    raise AssertionError('Timed out waiting for ' + str(probe))


def bundle_status(job, target):
    current = bundle_request('system/update-status')
    if current.get('id') != job['id'] or current.get('status') not in ('ready', 'completed', 'failed'):
        return None
    assert current['status'] == target, (job['action'], current.get('phase'), current.get('error'))
    return current


def select_bundle(record, damaged=False):
    package = packages / record['filename']
    if mem == '512':
        entry = dict(record, url='http://127.0.0.1:18971/bundle.tar.gz')
        if damaged:
            entry['sha256'] = '0' * 64
        linked = index / 'bundle.tar.gz'
        linked.unlink(missing_ok=True)
        linked.symlink_to(package)
        (index / 'latest.json').write_text(json.dumps({
            'format': 2, 'sourceCommit': record['sourceCommit'],
            'packages': {record['target']: entry},
        }))
    else:
        selected = data / 'input.tar.gz'
        if damaged:
            with package.open('rb') as f:
                selected.write_bytes(f.read(1024))
        else:
            shutil.copyfile(package, selected)


def verify_active_bundle(record, previous=None):
    health = bundle_wait(lambda: bundle_request('health'), 45)
    build = health['build']
    assert health['services']['grpc'] and health['status'] == 'ok'
    assert build['sourceCommit'] == record['sourceCommit']
    assert build['version'] == record['version']
    assert build['backendSha256'] == record['native'] == hashlib.sha256(Path('/proc/1/exe').read_bytes()).hexdigest()
    active = Path('/proc/1/exe').resolve().parents[2]
    if previous:
        assert build['instanceId'] != previous
        pointer = json.loads((root / '.rust-releases/active.json').read_text())
        assert active == root / '.rust-releases' / pointer['id']
        assert pointer['backendSha256'] == record['native']
    if token:
        assert bundle_request('user')['username'] == 'isolated'
        assert bundle_request('system/config')['info']['panelTitle'] == 'kept'
    manifest = json.loads((active / 'static/build-info.json').read_text())
    assert manifest['sourceCommit'] == record['sourceCommit']
    files = manifest['files']
    with urlopen(api, timeout=8) as res:
        html = res.read()
    assert hashlib.sha256(html).hexdigest() == files['dist/index.html']
    scripts = re.findall(r'(?:src|href)="\./([^"/]+\.(?:js|css))"', html.decode())
    assert scripts and any(s.endswith('.js') for s in scripts)
    compressed = 0
    for name in scripts:
        with urlopen(Request(api + name, headers={'Accept-Encoding': 'gzip'}), timeout=12) as res:
            body = res.read()
            if res.headers.get('Content-Encoding') == 'gzip':
                compressed += 1
                body = gzip.decompress(body)
            assert hashlib.sha256(body).hexdigest() == files['dist/' + name]
    assert compressed
    print('PID 1', build['sourceCommit'][:9], 'assets', len(scripts), 'gzip', compressed)
    return build['instanceId']


def no_workers(pid):
    if Path('/proc', str(pid)).exists():
        return False
    for stat in Path('/proc').glob('[0-9]*/stat'):
        try:
            state, parent, *_ = stat.read_text().rsplit(') ', 1)[1].split()
        except (FileNotFoundError, ProcessLookupError):
            continue
        if parent == '1' and state == 'Z':
            return False
    return True


def check_timer_slots(minimum):
    with sqlite3.connect('file:/ql/data/db/database.sqlite?mode=ro', uri=True) as db:
        rows = db.execute('SELECT id,scheduled_at,state,counted,exit_code FROM CronTriggers '
                          'WHERE scheduled_at IS NOT NULL ORDER BY scheduled_at').fetchall()
        assert not [r for r in rows if r[2] == 'skipped'], 'skipped scheduled run'
        if len(rows) < minimum or not all(r[2] == 'finished' for r in rows):
            return None
        assert all(r[3:] == (1, 0) for r in rows)
        assert db.execute('PRAGMA integrity_check').fetchone() == ('ok',)
    starts = (data / 'starts').read_text().splitlines()
    assert len(starts) == len(set(starts)) == len(rows)
    assert starts == [r[0] for r in rows]
    assert all(b[1] - a[1] == 6000 for a, b in zip(rows, rows[1:]))
    return len(rows)



# Measure the longest gap between successful health responses including
# timeouts and the PID 1 replacement. This is an upper bound on downtime.
class HealthWindow:
    def __init__(self):
        self.stop = threading.Event()
        self.success = []
        self.errors = 0
        self.thread = threading.Thread(target=self.watch, daemon=True)

    def probe(self):
        try:
            with urlopen(api + 'api/health', timeout=0.5) as response:
                health = json.load(response)
                if health['code'] == 200 and health['data']['status'] == 'ok':
                    self.success.append(time.monotonic())
                    return True
        except (OSError, ValueError, KeyError, http.client.HTTPException):
            pass
        self.errors += 1
        return False

    def watch(self):
        while not self.stop.wait(0.1):
            self.probe()

    def __enter__(self):
        bundle_wait(self.probe, 12)
        self.thread.start()
        return self

    def __exit__(self, error, *_):
        self.stop.set()
        self.thread.join(timeout=3)
        if error is None:
            assert not self.thread.is_alive()
            bundle_wait(self.probe, 15)
            self.result = dict(success=len(self.success), errors=self.errors,
                               maxGapMs=round(1000 * max(b - a for a, b in zip(self.success, self.success[1:]))))


# Keep real, touched working memory and ongoing CPU load in the same cgroup
# across upgrades. Cold restart ends that load. The scheduled workload persists.
def drive_pressure(size):
    block = bytearray(b'x') * (size << 20)
    started = time.process_time()
    count = 0
    while True:
        before = time.monotonic()
        block[count % len(block)] ^= 1
        hashlib.sha256(block).digest()
        count += 1
        if count == 1 or count % 8 == 0:
            (data / 'load.json.tmp').write_text(json.dumps(dict(mib=size, passes=count,
                                                               cpuSeconds=round(time.process_time() - started, 2))))
            (data / 'load.json.tmp').replace(data / 'load.json')
        time.sleep((time.monotonic() - before) * 0.6)


def workload(size):
    if not size:
        return ''
    assert size >= 32 and size <= int(mem) // 2
    process = multiprocessing.Process(target=drive_pressure, args=(size,), daemon=True)
    process.start()
    bundle_wait(lambda: (data / 'load.json').is_file(), 20)
    # Each scheduled command hashes 96 MiB and compresses and syncs 24 MiB
    # of generated log lines, overwriting one bounded file on each run.
    return """set -eu
python3 - <<'TASK_PY'
import gzip, hashlib, os
block = b'0123456789abcdef' * (1 << 16)
payload = block * 24
for _ in range(4):
    hashlib.sha256(payload).digest()
with open('/ql/data/load.gz', 'wb') as output:
    with gzip.GzipFile(fileobj=output, mode='wb', compresslevel=6) as compressed:
        compressed.write(payload)
    output.flush()
    os.fsync(output.fileno())
TASK_PY
"""

load_mib = int(os.environ.get('QL_TEST_LOAD_MIB') or '0')
if phase == 'apply':
    instance = verify_active_bundle(records[0])
    creds = {'username': 'isolated', 'password': secrets.token_hex(18)}
    bundle_request('user/init', creds)
    token = bundle_request('user/login', creds)['token']
    (data / 'session').write_text(token)
    bundle_request('system/config/panel-title', {'panelTitle': 'kept'})
    (data / 'scripts/watch.sh').write_text(
        'echo "$QL_TRIGGER_ID $EPOCHREALTIME" >> /ql/data/watch-starts\n'
        + workload(load_mib) + 'echo "$QL_TRIGGER_ID" >> /ql/data/starts\n')
    bundle_request('crons', {'name': 'watch', 'schedule': '*/6 * * * * *', 'command': 'bash /ql/data/scripts/watch.sh'})
    count = bundle_wait(lambda: check_timer_slots(2), 35)
    if mem == '512':
        index.mkdir()
        server = http.server.ThreadingHTTPServer(('127.0.0.1', 18971), functools.partial(
            http.server.SimpleHTTPRequestHandler, directory=str(index)))
        threading.Thread(target=server.serve_forever, daemon=True).start()
    workers = []
    # The disposable image must reject transport and gzip failures even
    # when no JS worker can start.
    node = Path(shutil.which('node')).resolve()
    mode = node.stat().st_mode & 0o777
    node.chmod(mode & ~0o111)
    assert not os.access(node, os.X_OK) and not shutil.which('node')
    for attempt in range(2):
        select_bundle(records[1], damaged=True)
        request = bundle_request('system/update', {})
        assert request['status'] == 'starting'
        failed = bundle_wait(functools.partial(bundle_status, request, 'failed'))
        if mem == '512':
            assert 'checksum' in failed['error']
        else:
            assert failed['phase'] == 'extracting' and 'Z_BUF_ERROR' in failed['error']
        bundle_wait(lambda: no_workers(failed['pid']), 8)
        workers.append(failed['pid'])
        assert verify_active_bundle(records[0]) == instance
        print('Rejected damaged download and reaped worker', attempt + 1)
    if absent:
        node.rename(node.with_name('disabled-js-engine'))
    elif not native_only:
        node.chmod(mode)
    transitions = []
    for candidate, route in [(records[1], 'system/reload'), (records[0], 'update/system')]:
        select_bundle(candidate)
        stage_at = time.time_ns() // 1000000
        staging = time.monotonic()
        request = bundle_request('system/update', {})
        assert request['status'] == 'starting'
        assert bundle_request('system/update', {})['id'] == request['id']
        bundle_request('system/reload', {}, expected=400)
        active = bundle_request('system/update-status')
        assert active['id'] == request['id'] and active['status'] == 'running', active.get('error')
        process = Path('/proc', str(active['pid']))
        assert (process / 'exe').samefile('/proc/1/exe')
        assert b'--stage-upgrade' in (process / 'cmdline').read_bytes().split(b'\0')
        ready = bundle_wait(functools.partial(bundle_status, request, 'ready'))
        staging_ms = round((time.monotonic() - staging) * 1000)
        assert ready['pid'] == active['pid']
        if mem == '512':
            assert ready['downloadedBytes'] == ready['totalBytes'] == candidate['size']
        bundle_wait(lambda: no_workers(ready['pid']), 8)
        workers.append(ready['pid'])
        assert ready['sourceCommit'] == candidate['sourceCommit']
        stage = Path('/proc/1/exe').resolve().parents[2] / '.tmp' / ready['stageDirectory']
        receipt = stage / 'prestart.json'
        prestart = json.loads(receipt.read_bytes())
        marker = stage / 'ready.json'
        selected = json.loads(marker.read_bytes())
        assert prestart['sourceCommit'] == candidate['sourceCommit']
        assert selected['nativePrestart'] == hashlib.sha256(receipt.read_bytes()).hexdigest()
        print('Downloaded and prestarted', ready['sourceCommit'][:9])
        body = {'type': 'system'} if route == 'system/reload' else {}
        if native_only:
            assert prestart['format'] == 2 and prestart['nativeRuntime']['rust'] == 1
            assert prestart['nativeRuntime']['backendSha256'] == candidate['native']
            assert not shutil.which('node') and not os.access(node, os.X_OK)
            assert prestart['execPath'] == ('' if absent else str(node))
        else:
            assert node == Path(prestart['execPath']) == Path(shutil.which('node')).resolve()
        if legacy:
            # Exactly the pre-existing on-disk receipt shape.
            prestart['format'] = 1
            del prestart['nativeRuntime']
            del selected['nativePrestart']
            receipt.write_text(json.dumps(prestart))
            marker.write_text(json.dumps(selected))
        elif not native_only:
            # Only in the disposable container layer, after the worker exited.
            # Require that neither PATH nor an absolute exec can start Node.
            node.chmod(mode & ~0o111)
            assert not os.access(node, os.X_OK) and not shutil.which('node')
        try:
            if not legacy:
                original = receipt.read_bytes()
                receipt.write_bytes(original + b' ')
                rejected = bundle_request(route, body)
                failure = bundle_wait(functools.partial(bundle_status, rejected, 'failed'))
                assert 'receipt' in failure['error']
                receipt.write_bytes(original)
                # A consistent set of new hashes must still fail a platform mismatch.
                manifest = stage / 'bundle.json'
                raw = manifest.read_bytes()
                altered = json.loads(raw)
                altered['target']['arch'] = 'wrong-abi'
                manifest.write_text(json.dumps(altered, separators=(',', ':')))
                proof = dict(prestart, manifestSha256=hashlib.sha256(manifest.read_bytes()).hexdigest())
                receipt.write_text(json.dumps(proof))
                marker.write_text(json.dumps(dict(selected, nativePrestart=hashlib.sha256(receipt.read_bytes()).hexdigest())))
                rejected = bundle_request(route, body)
                failure = bundle_wait(functools.partial(bundle_status, rejected, 'failed'))
                assert 'platform or runtime changed' in failure['error'], failure.get('error')
                manifest.write_bytes(raw)
                marker.write_text(json.dumps(selected))
                receipt.write_bytes(original)
                del raw, altered
                extra = stage / 'qinglong-develop/node_modules/fixture-unlisted'
                extra.write_text('not in manifest')
                rejected = bundle_request(route, body)
                failure = bundle_wait(functools.partial(bundle_status, rejected, 'failed'))
                assert 'extra bundle entry' in failure['error']
                extra.unlink()
                assert not list((root / '.rust-releases').glob('*.partial'))
                assert bundle_request('health')['build']['instanceId'] == instance
                print('Rejected changed receipt, wrong architecture and extra dependency, still serving')
            with HealthWindow() as health:
                apply_at = time.time_ns() // 1000000
                start = time.monotonic()
                job = bundle_request(route, body)
                assert bundle_request(route, body)['id'] == job['id']
                result = bundle_wait(functools.partial(bundle_status, job, 'completed'))
                elapsed = round((time.monotonic() - start) * 1000)
        finally:
            if not legacy and not native_only:
                node.chmod(mode)
        assert result['backendSha256'] == candidate['native']
        instance = verify_active_bundle(candidate, instance)
        count = bundle_wait(lambda: check_timer_slots(count + 1), 40)
        transitions.append({'route': route, 'commit': candidate['sourceCommit'], 'slots': count, 'applyMs': elapsed,
                            'stageMs': staging_ms, 'health': health.result,
                            'stageAt': stage_at, 'applyAt': apply_at})
    assert len(set(workers)) == 4
    (data / 'transitions').write_text(json.dumps([transitions, instance, workers]))
elif phase == 'reopen':
    token = (data / 'session').read_text()
    transitions, instance, workers = json.loads((data / 'transitions').read_text())
    verify_active_bundle(records[0], instance)
    before = int((data / 'before-reopen').read_text())
    assert before >= transitions[-1]['slots']
    count = bundle_wait(lambda: check_timer_slots(before + 1), 40)
    for exe in Path('/proc').glob('[0-9]*/exe'):
        assert exe.resolve().name not in ('node', 'pm2')
    if native_only:
        assert not shutil.which('node')
    with sqlite3.connect('file:/ql/data/db/database.sqlite?mode=ro', uri=True) as db:
        latency = db.execute('SELECT started_at-scheduled_at, finished_at-started_at FROM CronTriggers '
                             'WHERE scheduled_at IS NOT NULL AND state=\'finished\' ORDER BY scheduled_at').fetchall()
        assert len(latency) >= count and all(x is not None and y is not None for x, y in latency)
        slots = db.execute('SELECT scheduled_at, queued_at, started_at, command_started_at, finished_at, source '
                           'FROM CronTriggers WHERE scheduled_at IS NOT NULL ORDER BY scheduled_at LIMIT ?', (count,)).fetchall()
        assert len(slots) == count and all(s <= q <= a <= c <= f for s, q, a, c, f, _ in slots)
    marks = [line.split() for line in (data / 'watch-starts').read_text().splitlines()[:count]]
    assert [k for k, ts in marks] == (data / 'starts').read_text().splitlines()[:count]
    scripts = [int(float(ts) * 1000) - slot[0] for (_, ts), slot in zip(marks, slots)]
    assert len(scripts) == count and all(0 <= t <= slot[4] - slot[0] for t, slot in zip(scripts, slots))
    report = dict(slots=slots, scriptMs=scripts, mem=int(mem), timingMs=latency[:count], nativeOnly=native_only, nodeRemoved=absent, transitions=transitions, settled=count, cold=True, damagedRejected=True,
                  workersReaped=len(workers), duplicateReused=True, restartBlocked=True,
                  nodeExecutionDisabled=not legacy, legacyReceipt=legacy, rejectedStagedChanges=0 if legacy else 6,
                  nativeWorkersVerified=2, damagedWithoutNode=2)
    if load_mib:
        load = json.loads((data / 'load.json').read_text())
        assert load['mib'] == load_mib and load['passes'] > 8
        with gzip.open(data / 'load.gz') as stream:
            assert sum(len(chunk) for chunk in iter(lambda: stream.read(65536), b'')) == 24 << 20
        report['load'] = load
    (data / 'proof.json').write_text(json.dumps(report))
    print(report)
else:
    raise ValueError(phase)
