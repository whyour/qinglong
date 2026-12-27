"""Diagnostic only. Stage an export using the candidate extractor outside the HTTP upload path."""
import json
from pathlib import Path
import secrets
import subprocess as sp
import sys

image = json.loads(Path(sys.argv[1]).read_text())
source = Path(sys.argv[2]).read_text()
unpack = source.split('const UNPACK: &str = r#"')[1].split('"#;')[0]
check = r'''
from pathlib import Path
from http.client import HTTPConnection
import json, secrets, sqlite3, subprocess, sys, time
root = Path('/ql/data')
tmp = Path('/ql/.tmp')
account = {'username': 'fixture', 'password': secrets.token_hex(18)}
token = ''
def api(route, body=None, method='GET', archive=False):
    http = HTTPConnection('127.0.0.1',5700,timeout=8)
    headers = {'Content-Type':'application/json','X-Platform':'desktop'}
    if token:
        headers['Authorization'] = 'Bearer ' + token
    try:
        http.request(method,'/api/'+route,json.dumps(body) if body is not None else None,headers)
        reply = http.getresponse()
        raw = reply.read()
        assert reply.status == 200, (route,reply.status)
        if archive:
            return raw
        obj = json.loads(raw)
        assert obj['code']==200,(route,obj['code'])
        return obj.get('data')
    finally:
        http.close()
def ready():
    for _ in range(100):
        try:
            if 'isInitialized' in api('system'):
                return
        except (ConnectionError, OSError, AssertionError):
            pass
        time.sleep(.2)
    raise TimeoutError('panel readiness')
ready()
assert not api('system')['isInitialized']
api('user/init',account,'PUT')
token=api('user/login',account,'POST')['token']
file = root/'scripts/synthetic.js'
file.write_text('console.log("original")')
api('system/config/panel-title',{'panelTitle':'original'},'PUT')
data=api('system/data/export',{'type':['base','scripts']},'PUT',True)
file.write_text('changed')
api('system/config/panel-title',{'panelTitle':'changed'},'PUT')
assert api('system/config')['info']['panelTitle']=='changed'
assert not (tmp/'data').exists()
(tmp/'data.tgz').write_bytes(data)
subprocess.run(['python3','-I','-c',UNPACK,str(tmp),'db','upload','scripts','script-history'],
               check=True,stdout=subprocess.DEVNULL)
assert (tmp/'data/scripts/synthetic.js').read_text()=='console.log("original")'
assert file.read_text()=='changed'
api('update/data',{},'PUT')
for i in range(150):
    if file.exists() and file.read_text()=='console.log("original")':
        break
    time.sleep(.2)
assert file.read_text()=='console.log("original")'
ready()
token=''
token=api('user/login',account,'POST')['token']
assert api('user')['username']=='fixture'
assert api('health')['services']['grpc']
assert api('system/config')['info']['panelTitle']=='original'
db=sqlite3.connect(root/'db/database.sqlite')
assert db.execute('pragma integrity_check').fetchone()[0]=='ok'
print(json.dumps(dict(externalStaging=True,uploadTested=False,bytes=len(data),scriptRestored=True,
                      titleRestored=True,login=True,healthy=True,integrity='ok')))
'''
docker = ['docker', '--context', 'desktop-linux']
assert __debug__ and image['role'] in ['rust', 'historical']
assert 'Docker Desktop' in sp.check_output(
    docker + ['info', '--format', '{{.OperatingSystem}}'], text=True
)
assert sp.check_output(
    docker + ['context', 'inspect', 'desktop-linux', '-f', '{{.Endpoints.docker.Host}}'], text=True
).startswith('unix://')
cid = sp.check_output(
    docker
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
        'BIND_HOST=0.0.0.0',
        '-e',
        'TZ=UTC',
        '-e',
        'NO_PROXY=*',
        '-e',
        'no_proxy=*',
        '-e',
        'JWT_SECRET=' + secrets.token_hex(32),
        image['image'],
    ],
    text=True,
).strip()
try:
    result = sp.check_output(
        docker + ['exec', '-i', cid, 'python3', '-'],
        input='UNPACK=' + repr(unpack) + '\n' + check,
        text=True,
    )
    processes = sp.check_output(docker + ['top', cid, '-eo', 'pid,comm'], text=True).splitlines()[
        1:
    ]
    print(
        json.dumps(
            dict(image=image['image'], result=json.loads(result), processes=processes), indent=2
        )
    )
finally:
    sp.run(docker + ['rm', '-fv', cid], stdout=sp.DEVNULL, check=True)
