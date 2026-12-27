"""Single-window idle observation on a new synthetic panel. Includes the Python sampling process."""
import json
from pathlib import Path
import secrets
import subprocess as sp
import sys

sample = r'''
import http.client, json, time, secrets
from pathlib import Path
def call(url, method='GET', data=None, token=None):
    headers={'X-Platform':'desktop','Content-Type':'application/json'}
    if token:
        headers['Authorization']='Bearer '+token
    conn=http.client.HTTPConnection('127.0.0.1',5700,timeout=8)
    try:
        conn.request(method,'/api/'+url,None if data is None else json.dumps(data),headers)
        res=conn.getresponse()
        doc=json.loads(res.read())
        assert res.status==200 and doc['code']==200
        return doc.get('data')
    finally:
        conn.close()
for i in range(240):
    try:
        assert not call('system')['isInitialized']
        break
    except (ConnectionError,OSError):
        time.sleep(.25)
else:
    raise TimeoutError('cold start')
creds=dict(username='isolated',password=secrets.token_hex(18))
call('user/init','PUT',creds)
token=call('user/login','POST',creds)['token']
assert call('user',token=token)['username']=='isolated'
time.sleep(12)
assert call('health', token=token)['services']['grpc']
root=Path('/sys/fs/cgroup')
assert (root/'cpu.max').read_text().split()==['100000','100000']
assert int((root/'memory.max').read_text())==2**30 and int((root/'memory.swap.max').read_text())==0
def stat(name):
    return {key:int(value) for key,value in (row.split() for row in (root/name).read_text().splitlines())}
def read():
    return dict(total=int((root/'memory.current').read_text()),anon=stat('memory.stat')['anon'],
                cpu=stat('cpu.stat')['usage_usec'])
before=read()
t=time.monotonic()
time.sleep(30)
after=read()
seconds=time.monotonic()-t
assert call('health',token=token)['services']['grpc']
print(json.dumps(dict(before=before, after=after, seconds=seconds, cpuPct=(after['cpu']-before['cpu'])/seconds/1e4,
                      meanEndpointAnonMiB=(before['anon']+after['anon'])/(2*2**20), healthy=True)))
'''
cmd = ['docker', '--context', 'desktop-linux']
assert __debug__ and 'Docker Desktop' in sp.check_output(
    cmd + ['info', '--format', '{{.OperatingSystem}}'], text=True
)
assert sp.check_output(
    cmd + ['context', 'inspect', 'desktop-linux', '-f', '{{.Endpoints.docker.Host}}'], text=True
).startswith('unix://')
for file in sys.argv[1:]:
    image = json.loads(Path(file).read_text())
    spec = json.loads(sp.check_output(cmd + ['image', 'inspect', image['image']]))[0]
    assert spec['Id'] == image['image'] and spec['Config']['Labels']['ql.role'] == image['role']
    cid = sp.check_output(
        cmd
        + [
            'run',
            '-d',
            '--network',
            'none',
            '--pull=never',
            '--platform',
            image['platform'],
            '--cpus',
            '1',
            '--memory',
            '1g',
            '--memory-swap',
            '1g',
            '-e',
            'TZ=UTC',
            '-e',
            'NO_PROXY=*',
            '-e',
            'no_proxy=*',
            '-e',
            'BIND_HOST=0.0.0.0',
            '-e',
            'BIND_HOST_GRPC=127.0.0.1',
            '-e',
            'JWT_SECRET=' + secrets.token_hex(32),
            image['image'],
        ],
        text=True,
    ).strip()
    try:
        value = json.loads(
            sp.check_output(
                cmd + ['exec', '-i', cid, 'python3', '-'], input=sample, text=True, timeout=150
            )
        )
        value.update(
            image=image['image'],
            role=image['role'],
            cid=cid,
            processes=sp.check_output(
                cmd + ['top', cid, '-eo', 'pid,comm'], text=True
            ).splitlines()[1:],
        )
    finally:
        sp.run(cmd + ['rm', '-fv', cid], check=True, stdout=sp.DEVNULL)
    print(json.dumps(value), flush=True)
