#!/usr/bin/env python3
"""Check the built pair offline. Only the disposable handback gets the opt-in."""
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import time

if not __debug__:
    raise RuntimeError("verification requires assertions")
candidate, output = map(Path, sys.argv[1:])
source = json.loads((candidate / "image.json").read_text())
revision = os.environ["SOURCE_COMMIT"]
target = os.environ["TARGET_NAME"]
platform = os.environ["PLATFORM"]
tag = f"ql-rust-rollback:{target}-{revision}"
binary = "/ql/bin/qinglong-server"
legacy = "/ql/bin/qinglong-runtime-shadow"
flags = ["--pull=never", "--network=none", "--platform", platform]
if target == "armv6-musl":
    flags += ["-e", "QEMU_CPU=arm1176"]


def docker(*args):
    return subprocess.check_output(["docker", *args], text=True, timeout=120).strip()


def inspect(kind, ref):
    return json.loads(docker(kind, "inspect", ref))[0]


def handback(image):
    containers = []
    label = "ql-check=" + secrets.token_hex(16)
    secret = "JWT_SECRET=" + secrets.token_hex(32)

    def start(ref, *extra):
        cid = docker("run", "-d", *flags, "--label", label, "--cpus=1",
                     "--memory=1g", "--memory-swap=1g", "-e", secret,
                     *extra, ref)
        containers.append(cid)
        for _ in range(62):
            view = inspect("container", cid)
            assert view["Image"] == ref and view["State"]["Running"], ref
            if view["State"]["Health"]["Status"] == "healthy":
                return cid
            time.sleep(1)
        raise TimeoutError(f"health check failed for {ref}")

    try:
        first = start(source["image"])
        mount, = inspect("container", first)["Mounts"]
        assert mount["Type"] == "volume" and mount["Destination"] == "/ql/data"
        docker("exec", first, "test", "-d", "/ql/data/config/.rust-scheduler")
        docker("stop", "--time", "12", first)
        assert not inspect("container", first)["State"]["Running"]
        assert not docker("ps", "-q", "--filter", "volume=" + mount["Name"])
        second = start(image, "-e", "QL_RUST_ROLLBACK=1", "--mount",
                       "type=volume,src=" + mount["Name"] + ",dst=/ql/data")
        docker("exec", second, "python3", "-I", "-c", """
import pathlib,sqlite3
assert not pathlib.Path('/ql/data/config/.rust-scheduler').exists()
db=sqlite3.connect('file:/ql/data/db/database.sqlite?mode=ro',uri=True)
assert db.execute('PRAGMA integrity_check').fetchall()==[('ok',)]
assert not db.execute('PRAGMA foreign_key_check').fetchall()
assert not db.execute("SELECT 1 FROM sqlite_master WHERE name IN ('RustCronFence','RustCronProduction','RustCronRollback')").fetchall()
assert not db.execute('SELECT 1 FROM RustCronTransfer').fetchall()
assert db.execute('SELECT id FROM RustCronLegacy').fetchall()==[(1,)]
""")
    finally:
        for cid in reversed(containers):
            assert inspect("container", cid)["Config"]["Labels"]["ql-check"] == label.split("=")[1]
            docker("rm", "-fv", cid)


spec = inspect("image", tag)
image = spec["Id"]
config = spec["Config"]
labels = config["Labels"]
assert source["role"] == "rust" and source["platform"] == platform
assert spec["Os"] == "linux" and spec["Architecture"] == platform.split("/")[1]
assert labels["org.opencontainers.image.revision"] == source["revision"] == revision
assert labels["ql.role"] == "rust-rollback" and labels["ql.rust.target"] == "linux-" + target
assert not {"QL_RUST_PANEL=1", "QL_RUST_STARTUP=1", "QL_RUST_ROLLBACK=1"}.intersection(config["Env"])
probe = json.loads(docker("run", "--rm", *flags, "--entrypoint", binary, image, "--upgrade-probe"))
assert probe == source["probe"] and probe["target"] == "linux-" + target
hashes = docker("run", "--rm", *flags, "--entrypoint", "sha256sum", image, binary, legacy).splitlines()
digest = source["binarySha256"]
assert [line.split()[0] for line in hashes] == [digest] * 2
smoke = target in ("x64-musl", "x64-glibc")
if smoke:
    handback(image)
result = dict(tag=tag, image=image, revision=revision, role="rust-rollback", platform=platform,
              bytes=spec["Size"], probe=probe, binarySha256=digest,
              standalone=source["image"], handback="passed" if smoke else "not-run")
(output / "image.json").write_text(json.dumps(result, indent=2) + "\n")
print(json.dumps(result))
