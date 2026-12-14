#!/usr/bin/env python3
"""Create experimental format-2 cross bundles from one trusted, tested base.

Usage: package-matrix.py BASE.tar.gz SQLITE-RELEASE.json BINDINGS OUTPUT TRIPLE
Uses the same environment as check-linux-targets.py. Never carry the builder's
Node preflight identity into another platform. Probe the staged dependencies
and the actual archive in disposable containers using the target Node.
"""
import copy
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tempfile

if not __debug__:
    sys.exit("verification requires Python assertions")
base, release, bindings, output = map(Path, sys.argv[1:5])
triple = sys.argv[5]
assert re.fullmatch(r'[a-z0-9_]+-unknown-linux-[a-z0-9]+', triple)
work = Path(os.environ['QL_MATRIX_WORK']).resolve() / triple
commit = os.environ['QL_RUST_SOURCE_COMMIT']
record = json.loads((work / 'result.json').read_text())
assert record['profile'] == 'release' and record['linked'] and record['ran']
assert record['commit'] == commit and record['target'] == triple
probe = record['--upgrade-probe']
assert probe['sourceCommit'] == commit and probe['sqlite'] == 42 and probe['slot'] == 2208988860000
key = probe['target']
platform, arch, libc = key.split('-')
assert platform == 'linux' and libc in ('glibc', 'musl')
machine = {'x64': 62, 'ia32': 3, 'armv6': 40, 'armv7': 40, 'arm64': 183, 'ppc64': 21, 's390x': 22}[arch]
big = arch == 's390x'
arm = arch in ('armv6', 'armv7')
node_arch = 'arm' if arm else arch
exe = Path(os.environ['CARGO_TARGET_DIR']) / triple / 'release/qinglong-runtime-shadow'
native = 'static/build/qinglong-runtime-shadow'
info = 'static/build-info.json'
binding = 'source/node_modules/.pnpm/@whyour+sqlite3@2.0.0/node_modules/@whyour/sqlite3/lib/binding/'
old = binding + 'napi-v6-linux-x64/node_sqlite3.node'
new = binding + f'napi-v6-linux-{node_arch}/node_sqlite3.node'


def sha(data):
    return hashlib.sha256(data).hexdigest()


def encode(data):
    return (json.dumps(data, separators=(',', ':'), ensure_ascii=False) + '\n').encode()


def verify_elf(data):
    assert data[:4] == b'\x7fELF'
    assert data[4] == (1 if arm or arch == 'ia32' else 2)
    assert data[5] == (2 if big else 1)
    assert int.from_bytes(data[18:20], 'big' if big else 'little') == machine
    if arm:
        assert int.from_bytes(data[36:40], 'little') & 0x400  # ARM hard float


def sqlite_binding():
    name = f'napi-v6-linux-{node_arch}-{libc}' + ('-' + arch if arm else '') + '.tar.gz'
    version = json.loads(release.read_text())
    assert version['tag_name'] == 'v2.0.0'
    asset, = [a for a in version['assets'] if a['name'] == name]
    archive = (bindings / name).read_bytes()
    assert len(archive) == asset['size'] and 'sha256:' + sha(archive) == asset['digest']
    with tarfile.open(fileobj=io.BytesIO(archive)) as src:
        member, = [m for m in src if m.isfile() and m.name.endswith('/node_sqlite3.node')]
        assert member.size < 16 << 20
        payload = src.extractfile(member).read()
    verify_elf(payload)
    with tempfile.NamedTemporaryFile(dir=work) as tmp:
        tmp.write(payload)
        tmp.flush()
        dynamic = subprocess.check_output(['readelf', '-d', tmp.name], text=True)
        assert ('[libc.musl-' if libc == 'musl' else '[libc.so.6]') in dynamic
    return payload, asset['digest']


def node_probe(package, expected, addon=None):
    # Only a previously verified host archive or our own new package enters
    # this step. All module execution takes place in a read-only container.
    with tempfile.TemporaryDirectory(dir=work) as tmp:
        subprocess.run(['tar', '-xzf', package, '--no-same-owner', '-C', tmp, 'qinglong/source'], check=True)
        root = Path(tmp) / 'qinglong'
        if addon is not None:
            previous = root / old
            assert previous.resolve() == previous and root in previous.parents
            previous.unlink()
            previous.parent.rmdir()
            (root / new).parent.mkdir()
            (root / new).write_bytes(addon)
            (root / new).chmod(0o755)
        helper = Path(__file__).with_name('verify-matrix-node.sh')
        data = json.loads(subprocess.check_output(['bash', helper, key, root / 'source']))
        assert data['target'] == key and data['sqlite'] == 42
        assert data['lockfileSha256'] == expected['lockfileSha256']
        assert data['bindingSha256'] == sha((root / new).read_bytes())
        stamp = data['profile']
        assert stamp['format'] == 1 and stamp['napi'] >= expected['nodeApi']
        assert re.fullmatch(r'[0-9a-f]{64}', stamp['nodeSha256'])
        assert tuple(map(int, stamp['node'].removeprefix('v').split('.'))) >= tuple(
            map(int, expected['nodeMinimum'].split('.')))
        return stamp


def rewrite(source, destination, manifest, build, binary, addon):
    paths = manifest['files']
    assert [p for p in paths if p.endswith('.node')] == [old]
    assert build['files'][native[7:]] == paths[native]['sha256']
    assert build['lockfileSha256'] == manifest['lockfileSha256']
    assert build['sourceCommit'] == manifest['sourceCommit'] == commit and not build['dirty']
    # Cross-linking is not a Node ABI or dependency smoke test.
    build['rustUpgrade'] = node_probe(base, manifest, addon)
    build['files'][native[7:]] = sha(binary)
    replacements = {info: encode(build), native: binary, new: addon}
    paths[new] = paths.pop(old)
    for path, contents in replacements.items():
        paths[path]['sha256'] = sha(contents)
    target = dict(platform='linux', arch=arch, libc=libc, endianness='BE' if big else 'LE',
                  libcMinimum='2.36' if libc == 'glibc' else '1.2.6')
    if arm:
        target['armFloatAbi'] = 'hard'
    manifest['target'] = target
    replacements['bundle.json'] = encode(manifest)
    with destination.open('xb') as output_file, gzip.GzipFile(
            filename='', fileobj=output_file, mode='wb', compresslevel=6, mtime=0) as zipped, \
            tarfile.open(mode='w|', fileobj=zipped, format=tarfile.PAX_FORMAT) as dest:
        for entry in source:
            member = copy.copy(entry)
            member.pax_headers = {}
            if member.name == 'qinglong/' + old.rsplit('/', 1)[0]:
                member.name = 'qinglong/' + new.rsplit('/', 1)[0]
            elif member.name == 'qinglong/' + old:
                member.name = 'qinglong/' + new
            name = member.name.removeprefix('qinglong/')
            if name in replacements:
                member.size = len(replacements[name])
                dest.addfile(member, io.BytesIO(replacements.pop(name)))
            else:
                dest.addfile(member, source.extractfile(entry) if entry.isfile() else None)
    assert not replacements


def check_archive(filename, manifest):
    pending = dict(manifest['files'])
    seen = set()
    with tarfile.open(filename, 'r|gz') as archive:
        for m in archive:
            assert m.name not in seen and '..' not in Path(m.name).parts
            seen.add(m.name)
            assert m.name == 'qinglong' or m.name.startswith('qinglong/')
            if m.isdir():
                continue
            name = m.name.removeprefix('qinglong/')
            if name == 'bundle.json':
                assert json.load(archive.extractfile(m)) == manifest
                continue
            expected = pending.pop(name)
            if m.issym():
                assert expected == dict(type='link', link=m.linkname)
            else:
                assert m.isfile()
                digest = hashlib.file_digest(archive.extractfile(m), 'sha256').hexdigest()
                assert expected == dict(type='file', mode=m.mode & 0o777, sha256=digest)
    assert not pending and 'qinglong/bundle.json' in seen


original = json.loads(Path(str(base) + '.json').read_text())
assert original['sourceCommit'] == commit and original['target'] == 'linux-x64-glibc'
assert original['filename'] == base.name and original['sha256'] == sha(base.read_bytes())
binary = exe.read_bytes()
assert sha(binary) == record['sha256']
verify_elf(binary)
output.mkdir(parents=True, exist_ok=True)
filename = f'qinglong-{commit}-{key}.tar.gz'
with tempfile.TemporaryDirectory(dir=output) as scratch:
    archive = Path(scratch) / filename
    with tarfile.open(base) as source:
        manifest = json.load(source.extractfile('qinglong/bundle.json'))
        build = json.load(source.extractfile('qinglong/' + info))
        if key == original['target']:
            assert sha(binary) == build['files'][native[7:]]
            archive.write_bytes(base.read_bytes())
            metadata = original
        else:
            addon, origin = sqlite_binding()
            rewrite(source, archive, manifest, build, binary, addon)
            metadata = dict(format=2, sourceCommit=commit, version=manifest['version'], target=key,
                            filename=filename, size=archive.stat().st_size, sha256=sha(archive.read_bytes()),
                            bindingArchive=origin)
    check_archive(archive, manifest)
    assert node_probe(archive, manifest) == build['rustUpgrade']
    metadata['nodeVerified'] = build['rustUpgrade']
    sidecar = Path(str(archive) + '.json')
    sidecar.write_bytes(encode(metadata))
    archive.replace(output / filename)
    sidecar.replace(output / sidecar.name)
print(key, 'verified', len(manifest['files']), metadata['size'], metadata['sha256'])
