const test = require('node:test');
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const path = require('node:path');

test('receipt creation retries collisions, keeps private permissions and never follows symlinks', () => {
  const result = spawnSync(
    'python3',
    [
      '-I',
      '-S',
      '-c',
      `
import os,runpy,sys,tempfile
create=runpy.run_path(sys.argv[1])['open_receipt_file']
with tempfile.TemporaryDirectory() as directory:
    victim=os.path.join(directory,'victim')
    with open(victim,'w') as f:f.write('unchanged')
    collision=os.path.join(directory,'receipt-'+bytes(8).hex())
    os.symlink(victim,collision)
    random=os.urandom
    answers=iter([bytes(8),bytes([1])*8])
    os.urandom=lambda n:next(answers)
    old=os.umask(0)
    try:
        out,name=create(directory,'receipt-')
        with out:out.write('complete')
    finally:
        os.umask(old)
        os.urandom=random
    assert open(victim).read()=='unchanged'
    assert open(name).read()=='complete'
    assert os.stat(name).st_mode & 0o777 == 0o600
    assert not os.get_inheritable(os.open(name,os.O_RDONLY))
    os.urandom=lambda n:bytes(8)
    try:create(directory,'receipt-')
    except FileExistsError:pass
    else:raise AssertionError('collision must fail closed')
    os.urandom=random
    prefix='.pending.'+'a'*120+'.full-SIGSTKFLT-'+'9'*16+'-'+'a'*64+'-'
    out,name=create(directory,prefix)
    out.close()
    assert len(os.path.basename(name))<=255
`,
      path.resolve('shell/cron-command.py'),
    ],
    { encoding: 'utf8' },
  );
  assert.equal(result.status, 0, result.stderr);
});

test('bound log supervisor publishes a verified receipt without directly importing thread or tempfile machinery', () => {
  const result = spawnSync(
    'python3',
    [
      '-I',
      '-S',
      '-c',
      `
import builtins,os,runpy,sys
from tempfile import TemporaryDirectory
with TemporaryDirectory() as directory:
    sys.modules.pop('threading',None)
    sys.modules.pop('tempfile',None)
    source=sys.argv[1]
    original_import=builtins.__import__
    def guarded_import(name,globals=None,locals=None,fromlist=(),level=0):
        # Python 3.14 ctypes imports threading through sysconfig. Allow standard
        # library dependencies, but reject the supervisor's own relay fallback.
        if globals and globals.get('__file__')==source:
            assert name!='tempfile'
            if sys.platform=='linux':assert name!='threading'
        return original_import(name,globals,locals,fromlist,level)
    builtins.__import__=guarded_import
    sys.argv=[source,'printf test',str(os.getppid()),os.path.join(directory,'exit'),'unused','unused','log-output',os.path.join(directory,'log')]
    os.environ['QL_TRIGGER_ID']='test'
    assert runpy.run_path(source)['main']()==0
    assert 'tempfile' not in sys.modules
    assert open(os.path.join(directory,'log')).read()=='test'
    import json,hashlib
    receipt=json.load(open(os.path.join(directory,'exit')))
    assert receipt['code']==0
    fields=['test',receipt['code'],receipt['signal'],receipt['time']]
    assert receipt['checksum']==hashlib.sha256(json.dumps(fields,separators=(',',':')).encode('ascii')).hexdigest()
`,
      path.resolve('shell/cron-command.py'),
    ],
    { input: 'run\n', encoding: 'utf8' },
  );
  assert.equal(result.status, 0, result.stderr);
});
