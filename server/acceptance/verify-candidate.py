"""Verify the loaded CI image and the corresponding update before exporting it."""
import hashlib
import tarfile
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
python, repository = {
    "candidate": ("3.12", "ql-rust-check"),
    "python311": ("3.11", "ql-rust-py311"),
    "python314": ("3.14", "ql-rust-py314"),
    "python315": ("3.15", "ql-rust-py315"),
}[output.name]
tag = f"{repository}:{name}-{revision}"
binary = "/ql/bin/qinglong-server"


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
archive, = (output.parent / "candidate/upgrade").glob("*.tar.gz")
package = json.loads(Path(str(archive) + ".json").read_text())
assert package["sourceCommit"] == revision and package["target"] == "linux-" + name
assert package["sha256"] == digest(archive) and package["size"] == archive.stat().st_size
assert package["rustUpgrade"]["backendSha256"] == build["sha256"]
with tarfile.open(archive, "r:gz") as tar:
    names = {member.name for member in tar}
    assert "qinglong/static/build/qinglong-runtime-shadow" in names
    assert "qinglong/source/shell/preload/script-api.cjs" in names
    assert "qinglong/source/node_modules/sqlite3/lib/node_sqlite3.node" in names
    for prefix in ("qinglong/static/build/app.js", "qinglong/source/back/",
                   "qinglong/source/bin/", "qinglong/source/node_modules/.pnpm/",
                   "qinglong/source/node_modules/sqlite3/vendor/", "qinglong/source/shell/start.sh",
                   "qinglong/source/shell/panel-service.sh", "qinglong/source/data/"):
        assert not any(file.startswith(prefix) for file in names), prefix
spec, = json.loads(docker("image", "inspect", tag))
image = spec["Id"]
config = spec["Config"]
labels = config["Labels"]
assert labels["org.opencontainers.image.revision"] == labels["ql.ui.revision"] == revision
assert labels["ql.role"] == "rust" and "QL_RUST_PANEL=1" in config["Env"]
assert labels["ql.python"] == python
cache = "/ql/data/dep_cache/python3" if python == "3.11" else "/ql/data/dep_cache/python" + python
for key in ("PYTHON_HOME", "PYTHONUSERBASE"):
    assert f"{key}={cache}" in config["Env"]
assert f"PIP_CACHE_DIR={cache}/pip" in config["Env"]
branch = os.environ["SOURCE_BRANCH"]
if branch not in ("master", "rust"):
    branch = "develop"
assert "QL_BRANCH=" + branch in config["Env"]
assert config["Healthcheck"]["Test"] == ["CMD", binary, "--healthcheck"]
assert spec["Os"] == "linux" and spec["Architecture"] == platform.split("/")[1]
flags = ["--pull=never", "--network=none", "--platform", platform]
if name == "armv6-musl":
    flags.extend(["-e", "QEMU_CPU=arm1176"])
probe = json.loads(docker("run", "--rm", *flags, "--entrypoint", binary, image, "--upgrade-probe"))
assert probe == dict(format=1, sourceCommit=revision, sqlite=42, slot=2208988860000,
                     target="linux-" + name), probe
cid = docker("run", "-d", *flags, "--cpus=1", "--memory=1g", "--memory-swap=1g",
             "-e", "QL_RUST_PANEL=0", "-e", "QL_RUST_ROLLBACK=1", image)
try:
    for _ in range(90):
        state = json.loads(docker("inspect", "-f", "{{json .State}}", cid))
        if not state["Running"] or state["Health"]["Status"] == "healthy":
            break
        time.sleep(1)
    assert state["Running"] and state["Health"]["Status"] == "healthy", state["Status"]
    assert docker("inspect", "-f", "{{.Image}}", cid) == image
    assert docker("exec", cid, "sha256sum", binary).split()[0] == build["sha256"]
    # Under Linux binfmt_misc, /proc/1/exe may point at the QEMU interpreter.
    # Require the exact native invocation even in that case.
    exe = docker("exec", cid, "readlink", "/proc/1/exe")
    argv = docker("exec", cid, "cat", "/proc/1/cmdline").rstrip("\0").split("\0")
    if exe != binary:
        assert platform not in ("linux/amd64", "linux/arm64"), (name, exe)
        assert "qemu-" in Path(exe).name, (name, exe)
    assert [binary, "--http", "/ql/data/db/database.sqlite", "5700"] == argv[-4:], (name, exe, argv)
    assert docker("exec", cid, "python3", "-c",
                  "import sys,requests; print('%d.%d' % sys.version_info[:2])") == python
    docker("exec", cid, "sh", "-ec",
           "test ! -e /ql/back && test ! -e /ql/shell/start.sh && "
           "test -s /ql/node_modules/sqlite3/lib/node_sqlite3.node && test ! -e /ql/node_modules/@grpc && "
           "test ! -e /ql/shell/panel-service.sh && test -s /ql/data/.panel-jwt")
    docker("exec", cid, binary, "--healthcheck")
    docker("exec", cid, "sh", "-ec",
           "test -x /usr/local/bin/task && test -s /ql/static/dist/index.html && "
           "test ! -d /ql/static/build && ! command -v pm2")
    # Exercise both privileged writes in the disposable, offline container.
    if name in ("x64-musl", "x64-glibc"):
        docker("exec", "-i", cid, "python3", "-", input=r"""
import http.client
import json
from pathlib import Path
import secrets

headers = {"X-Platform": "desktop", "Content-Type": "application/json"}
credentials = {"username": "isolated", "password": secrets.token_hex(20)}
for method, route, body in [
    ("PUT", "user/init", credentials),
    ("POST", "user/login", credentials),
    ("PUT", "system/config/timezone", {"timezone": "Etc/UTC"}),
    ("PUT", "system/config/linux-mirror", {"linuxMirror": "http://127.0.0.1:18765"}),
]:
    conn = http.client.HTTPConnection("127.0.0.1", 5700, timeout=20)
    conn.request(method, "/api/" + route, json.dumps(body), headers)
    res = conn.getresponse()
    payload = res.read()
    conn.close()
    assert res.status == 200, (route, res.status)
    if route.endswith("linux-mirror"):
        assert int(res.getheader("ql-task-pid")) > 1
    else:
        result = json.loads(payload)
        assert result["code"] == 200, route
        if route == "user/login":
            headers["Authorization"] = "Bearer " + result["data"]["token"]
assert Path("/etc/timezone").read_text().strip() == "Etc/UTC"
assert Path("/etc/localtime").samefile("/usr/share/zoneinfo/Etc/UTC")
sources = [Path("/etc/apk/repositories"), Path("/etc/apt/sources.list"),
           Path("/etc/apt/sources.list.d/debian.sources")]
assert any(p.is_file() and "127.0.0.1:18765" in p.read_text() for p in sources)
""")
        # These are script-only calls. Neither a panel token nor an open-app token
        # is available to this process, and the container has no network.
        docker("exec", "-i", cid, "node", "-", input=r"""
const assert = require("node:assert/strict");
const fs = require("node:fs");
const client = require("/ql/shell/preload/client.js");
(async () => {
  for (const ext of ["js","py"]) {
    assert.ok(fs.statSync("/ql/data/config/task_before." + ext).isFile());
    assert.ok(fs.statSync("/ql/shell/preload/__ql_notify__." + ext).size);
  }
  const envs = [{name:"CI_SCRIPT_TEST",value:"ok"}];
  assert.equal((await client.createEnv({envs})).code, 200);
  const result = await client.getEnvs({searchValue:"CI_SCRIPT_TEST"});
  assert.equal(result.data[0].value, "ok");
  assert.equal((await client.deleteEnvs({ids:[result.data[0].id]})).code, 200);
  assert.equal((await client.getCrons()).code, 200);
  assert.equal((await client.recordNotifyLog({title:"check",success:true})).code,200);
  client.close();
})().catch(error=>{console.error(error);process.exitCode=1;});
""")
    # The Docker daemon needs PID to select processes belonging to the container.
    lines = docker("top", cid, "-eo", "pid,comm").splitlines()
    assert len(lines) >= 2 and lines[0].split()[0] == "PID"
    commands = {line.split(None, 1)[1].strip().lower() for line in lines[1:]}
    assert not any(cmd.startswith(("node", "pm2")) for cmd in commands)
finally:
    docker("rm", "-fv", cid)
meta = dict(branch=branch, python=python, tag=tag, image=image, role="rust", revision=revision, ui=revision,
            platform=platform, bytes=spec["Size"], binarySha256=build["sha256"],
            probe=probe, healthcheck=config["Healthcheck"], bundleSha256=package["sha256"])
(output / "image.json").write_text(json.dumps(meta, indent=2) + "\n")
print(json.dumps(meta))
