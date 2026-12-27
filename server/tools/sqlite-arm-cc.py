#!/usr/bin/env python3
"""Align SQLite 3.50.2's temporary SrcList on 32-bit ARM.

Compiler adapter for the locked amalgamation, until the bundled SQLite
contains the union-based fix in upstream src/resolve.c. Leave the Cargo
registry and other translation units untouched. Preserve sanitizer checks.
"""
import hashlib
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile

compiler = shlex.split(os.environ['QL_ARM_REAL_CC'])
args = sys.argv[1:]
inputs = [i for i, arg in enumerate(args) if Path(arg).name == 'sqlite3.c']
if not inputs:
    os.execvp(compiler[0], [*compiler, *args])
if len(inputs) != 1:
    sys.exit('expected one SQLite translation unit')
index = inputs[0]
source = Path(args[index]).resolve()
contents = source.read_bytes()
expected = 'c9a0b6829b81d5f1b78392181f09744c818117a725667411d517b98149fcd3be'
declaration = b'  u8 srcSpace[SZ_SRCLIST_1];'
if hashlib.sha256(contents).hexdigest() != expected or contents.count(declaration) != 1:
    sys.exit('SQLite changed; review and retire the ARM alignment adapter')
with tempfile.TemporaryDirectory(prefix='ql-arm-sqlite-') as work:
    copy = Path(work) / 'sqlite3.c'
    copy.write_bytes(contents.replace(declaration, b'  _Alignas(SrcList) u8 srcSpace[SZ_SRCLIST_1];'))
    args[index] = str(copy)
    print('Applied SQLite 3.50.2 ARM SrcList alignment', file=sys.stderr)
    sys.exit(subprocess.run([*compiler, '-iquote', str(source.parent), *args]).returncode)
