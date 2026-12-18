"""Verify the loaded CI image and the corresponding update before exporting it."""
import hashlib
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import time

if not __debug__:
    raise SystemExit("Run with Python assertions enabled")
output = Path(sys.argv[1])
revision = os.environ["SOURCE_COMMIT"]
name = os.environ["TARGET_NAME"]
platform = os.environ["PLATFORM"]
tag = f"ql-rust-check:{name}-{revision}"
binary = "/ql/bin/qinglong-runtime-shadow"


def docker(*args, **kwargs):
    return subprocess.check_output(
        ["docker", *args], text=True, timeout=120, **kwargs
    ).strip()


def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


build = json.loads((output / "build.json").read_text())
assert build["commit"] == revision and build["profile"] == "release" and build["linked"]
archive, = (output / "upgrade").glob("*.tar.gz")
package = json.loads(Path(str(archive) + ".json").read_text())
assert package["sourceCommit"] == revision and package["target"] == "linux-" + name
assert package["sha256"] == digest(archive) and package["size"] == archive.stat().st_size
assert package["rustUpgrade"]["backendSha256"] == build["sha256"]
spec, = json.loads(docker("image", "inspect", tag))
image = spec["Id"]
config = spec["Config"]
labels = config["Labels"]
assert labels["org.opencontainers.image.revision"] == labels["ql.ui.revision"] == revision
assert labels["ql.role"] == "rust" and "QL_RUST_PANEL=1" in config["Env"]
assert config["Healthcheck"]["Test"] == ["CMD", binary, "--healthcheck"]
assert spec["Os"] == "linux" and spec["Architecture"] == platform.split("/")[1]
flags = ["--pull=never", "--network=none", "--platform", platform]
if name == "armv6-musl":
    flags.extend(["-e", "QEMU_CPU=arm1176"])
probe = json.loads(docker("run", "--rm", *flags, "--entrypoint", binary, image, "--upgrade-probe"))
assert probe == dict(format=1, sourceCommit=revision, sqlite=42, slot=2208988860000,
                     target="linux-" + name), probe
cid = docker("run", "-d", *flags, "--cpus=1", "--memory=1g", "--memory-swap=1g",
             "-e", "JWT_SECRET=" + secrets.token_hex(32), image)
try:
    for _ in range(90):
        state = json.loads(docker("inspect", "-f", "{{json .State}}", cid))
        if not state["Running"] or state["Health"]["Status"] == "healthy":
            break
        time.sleep(1)
    assert state["Running"] and state["Health"]["Status"] == "healthy", state["Status"]
    assert docker("inspect", "-f", "{{.Image}}", cid) == image
    assert docker("exec", cid, "sha256sum", binary).split()[0] == build["sha256"]
    docker("exec", cid, binary, "--healthcheck")
    docker("exec", cid, "sh", "-ec",
           "test -x /usr/local/bin/task && test -s /ql/static/dist/index.html && "
           "test ! -d /ql/static/build && ! command -v pm2")
    # The Docker daemon needs PID to select processes belonging to the container.
    lines = docker("top", cid, "-eo", "pid,comm").splitlines()
    assert len(lines) >= 2 and lines[0].split()[0] == "PID"
    commands = {line.split(None, 1)[1].strip().lower() for line in lines[1:]}
    assert not any(cmd.startswith(("node", "pm2")) for cmd in commands)
finally:
    docker("rm", "-fv", cid)
meta = dict(tag=tag, image=image, role="rust", revision=revision, ui=revision,
            platform=platform, bytes=spec["Size"], binarySha256=build["sha256"],
            probe=probe, healthcheck=config["Healthcheck"], bundleSha256=package["sha256"])
(output / "image.json").write_text(json.dumps(meta, indent=2) + "\n")
print(json.dumps(meta))
