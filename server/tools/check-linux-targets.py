#!/usr/bin/env python3
"""Build and execute the full panel per Linux target on an isolated x64 runner.

Requires rustc/cargo with matching std components, Zig cc/ar, QEMU user mode
and Debian cross sysroots. s390x-musl needs rust-src and Cargo -Zbuild-std.
No kernel binfmt registration or host package installation.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import time

# Rust target CPU, Zig CPU, Docker arch, emulator, GNU sysroot CPU
targets = [
    ('x86_64', 'x86_64', 'x64', '', ''),
    ('aarch64', 'aarch64', 'arm64', 'aarch64', 'aarch64'),
    ('powerpc64le', 'powerpc64le', 'ppc64', 'ppc64le', 'powerpc64le'),
    ('s390x', 's390x', 's390x', 's390x', 's390x'),
    ('i686', 'x86', 'ia32', 'i386', ''),
    ('arm', 'arm', 'armv6', 'arm', ''),
    ('armv7', 'arm', 'armv7', 'arm', ''),
]
root = Path(os.environ['QL_MATRIX_WORK']).resolve()
commit = os.environ['QL_RUST_SOURCE_COMMIT']
assert len(commit) == 40 and all(c in '0123456789abcdef' for c in commit)
root.mkdir(exist_ok=True, parents=True)
source = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('targets', nargs='*')
parser.add_argument('--export', type=Path, help='Only build one Release executable. Its probes must then run in the target image.')
args = parser.parse_args()
prefix = None if args.export else Path(os.environ['QL_SYSROOTS']).resolve()
zig = shutil.which('zig')
profile = os.environ.get('QL_MATRIX_PROFILE', 'debug')
if profile not in ('debug', 'release'):
    raise ValueError('invalid matrix build profile')
selected = set(args.targets)
if args.export and (len(selected) != 1 or profile != 'release'):
    parser.error('--export needs one target and a release build')
results = []


def run_target(cpu, zcpu, arch, emulator, sysroot, libc):
    abi = 'gnu' if libc == 'glibc' else ('musleabihf' if arch.startswith('armv') else 'musl')
    target = f'{cpu}-unknown-linux-{abi}'
    if selected and target not in selected:
        return
    print('Building', target, flush=True)
    folder = root / target
    folder.mkdir(exist_ok=True)
    record = dict(target=target, commit=commit, profile=profile, linked=False, ran=False)
    results.append(record)
    env = dict(os.environ, TZ='UTC', CARGO_PROFILE_DEV_DEBUG='0', CARGO_INCREMENTAL='0')
    triple = target.replace('-', '_')
    cargo = 'CARGO_TARGET_' + triple.upper()
    # Match the Debian 12 sysroot. An older Zig default omits mallinfo2.
    c_abi = 'gnu.2.36' if libc == 'glibc' else abi
    # The amd64 Debian package uses the native x64 Linux runner. Other
    # targets need Zig, even on arm64 (Ubuntu has a newer glibc than Debian).
    native = args.export and target == 'x86_64-unknown-linux-gnu' and os.uname().machine == 'x86_64'
    if not native and not zig:
        raise RuntimeError('Zig is required to cross compile')
    cc = [zig, 'cc', '-target', f'{zcpu}-linux-{c_abi}']
    if cpu == 'arm':
        cc.append('-mcpu=arm1176jzf_s')
    if cpu == 'armv7':
        cc.append('-mcpu=cortex_a7')
    if cpu == 'i686':
        cc.append('-mcpu=pentium4')
    tools = [] if native else [('cc', cc), ('ar', [zig, 'ar'])]
    for tool, command in tools:
        wrapper = folder / tool
        # cc-rs infers Clang and appends a Rust triple. Zig needs the
        # target selected above, without the "unknown" vendor component.
        wrapper.write_text('#!/bin/bash\nargs=()\nfor arg; do\n'
                           '  case "$arg" in --target=*) continue ;; esac\n'
                           '  args+=("$arg")\ndone\nexec ' + shlex.join(command) + ' "${args[@]}"\n')
        wrapper.chmod(0o700)
        env[tool.upper() + '_' + triple] = str(wrapper)
    if cpu in ('arm', 'armv7'):
        env['QL_ARM_REAL_CC'] = shlex.quote(env['CC_' + triple])
        env['CC_' + triple] = str(source / 'tools/sqlite-arm-cc.py')
    flags = ['-C', 'strip=symbols'] if args.export else []
    if cpu in ('i686', 'arm', 'armv7'):
        flags += ['--cfg', 'libc_unstable_musl_v1_2']
    command = ['cargo']
    if target == 's390x-unknown-linux-musl':
        command += ['-Zbuild-std=std,panic_abort']
    # Zig supplies libc for the custom s390x std and the ppc64le CRT.
    # The bundled ppc64le libc references a GCC-only _restfpr_30 helper.
    if cpu in ('s390x', 'powerpc64le') and libc == 'musl':
        flags += ['-C', 'link-self-contained=no', '-C', 'panic=abort', '-C', 'link-arg=-static']
        env[cargo + '_LINKER'] = str(folder / 'cc')
    elif libc == 'musl':
        env[cargo + '_LINKER'] = 'rust-lld'
        flags += ['-C', 'linker-flavor=ld.lld']
    elif emulator:
        env[cargo + '_LINKER'] = str(folder / 'cc')
    env[cargo + '_RUSTFLAGS'] = ' '.join(flags)
    command += ['build', '--locked']
    if native:
        env['RUSTFLAGS'] = ' '.join(flags)
    else:
        command += ['--target', target]
    if profile == 'release':
        command.append('--release')
    runner = []
    if cpu == 'i686' and os.environ.get('QL_I686_NATIVE') == '1':
        emulator = ''
    if emulator and not args.export:
        runner = ['qemu-' + emulator + '-static']
        if libc == 'glibc':
            runner += ['-L', str(prefix / (sysroot + '-linux-gnu'))]
        if cpu == 'arm':
            runner += ['-cpu', 'arm1176']
        elif cpu == 'armv7':
            runner += ['-cpu', 'cortex-a7']
    with (folder / 'build.log').open('w') as log:
        try:
            started = time.monotonic()
            subprocess.run(command, cwd=source, env=env, stdout=log, stderr=log, check=True, timeout=1800)
            exe = Path(env['CARGO_TARGET_DIR']) / ('' if native else target) / profile / 'qinglong-server'
            info = subprocess.check_output(['file', '-b', exe], text=True).strip()
            record.update(linked=True, size=exe.stat().st_size, elf=info,
                          sha256=hashlib.sha256(exe.read_bytes()).hexdigest(),
                          buildSeconds=round(time.monotonic() - started, 2), runner=runner)
            if args.export:
                args.export.mkdir(parents=True, exist_ok=False)
                shutil.copy2(exe, args.export / exe.name)
                (folder / 'result.json').write_text(json.dumps(record, indent=2) + '\n')
                print(target, 'exported for target-image verification', flush=True)
                return
            for action in ['--upgrade-probe', '--cron-slots']:
                output = subprocess.run([*runner, str(exe), action], env=env, cwd=folder,
                                        input='{"schedule":"0 * * * * *","after":2208988800000,"count":2}\n',
                                        text=True, stdout=subprocess.PIPE, stderr=log, check=True, timeout=90)
                value = json.loads(output.stdout)
                record[action] = value
                if action == '--upgrade-probe':
                    assert value == dict(format=1, sourceCommit=commit, sqlite=42, slot=2208988860000,
                                         target='linux-' + arch + '-' + libc), value
                else:
                    assert value == [2208988860000, 2208988920000], value
            record['ran'] = True
        except Exception as error:
            print(str(error), file=log)
            record['error'] = str(error)
    (folder / 'result.json').write_text(json.dumps(record, indent=2) + '\n')
    print(target, 'OK' if record['ran'] else 'FAIL', flush=True)


for row in targets:
    for kind in (['musl', 'glibc'] if row[0] in ('x86_64', 'aarch64', 'powerpc64le', 's390x') else ['musl']):
        run_target(*row, kind)
if selected - {r['target'] for r in results} or not all(r['linked' if args.export else 'ran'] and 'error' not in r for r in results):
    sys.exit(1)
