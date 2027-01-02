"""Exercise the actual image and both release payloads without network access."""
import hashlib
import runpy
import tarfile
import json
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import time

if not __debug__:
    raise SystemExit("Run with Python assertions enabled")
precedence = runpy.run_path(str(Path(__file__).resolve().parents[2] / "scripts/npm-panel/switch.py"))["precedence"]
current, prior, indexes, output = map(Path, sys.argv[1:])
meta = json.loads((current / "image.json").read_text())
baseline = json.loads((prior / "image.json").read_text())
target = meta["probe"]["target"]
assert meta["role"] == baseline["role"] == "rust"
assert target == baseline["probe"]["target"]
assert meta["revision"] != baseline["revision"]
output.mkdir(parents=True, exist_ok=True)


def docker(*args, timeout=120):
    return subprocess.check_output(["docker", *args], text=True, timeout=timeout).strip()


spec, = json.loads(docker("image", "inspect", meta["tag"]))
assert spec["Id"] == meta["image"]
assert spec["Config"]["Labels"]["org.opencontainers.image.revision"] == meta["revision"]
arch = docker("info", "--format", "{{.Architecture}}")
runner = {"x86_64": "amd64", "aarch64": "arm64"}.get(arch, arch)
assert spec["Architecture"] == meta["platform"].split("/")[1]
flags = ["--platform", meta["platform"], "--network=none", "--add-host=github.com:127.0.0.1",
         "--add-host=qn.whyour.cn:127.0.0.1",
         "--pull=never", "--cpus=1", "--memory=1g", "--memory-swap=1g",
         "-e", "QL_CHANNEL_TEST=1", "-e", "QL_TEST_TARGET=" + target,
         "-e", "CURL_CA_BUNDLE=/tmp/channel/cert.pem", "-e", "NO_PROXY=*", "-e", "no_proxy=*"]
if target == "linux-armv6-musl":
    flags.extend(["-e", "QEMU_CPU=arm1176"])
branches = ["develop", "master"]
# Only RC-aware binaries can be exercised on the isolated RC channel.
if meta.get("branch") == baseline.get("branch") == "rc":
    branches.append("rc")
if meta.get("branch") == "rust":
    branches.append("rust")
for branch in branches:
    # A fresh key per container, never exported, installed on the host or used for public traffic.
    with tempfile.TemporaryDirectory() as directory:
        folder = Path(directory)
        config = folder / "test.cnf"
        config.write_text("[req]\ndistinguished_name=dn\nx509_extensions=ext\nprompt=no\n"
                          "[dn]\nCN=github.com\n[ext]\nsubjectAltName=DNS:github.com,DNS:qn.whyour.cn\n"
                          "basicConstraints=critical,CA:TRUE\n")
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                        "-config", str(config), "-keyout", str(folder / "key.pem"),
                        "-out", str(folder / "cert.pem")], check=True, stderr=subprocess.DEVNULL)
        for label, image in (("current", meta), ("prior", baseline)):
            data = (indexes / label / (branch + ".json")).read_bytes()
            index = json.loads(data)
            assert index["sourceCommit"] == image["revision"]
            assert index["packages"][target]["sha256"] == image["bundleSha256"]
            assert index["packages"][target]["rustUpgrade"]["backendSha256"] == image["binarySha256"]
            (folder / (label + ".json")).write_bytes(data)
        # Pre-preview binaries map an unknown branch to master. Avoid activating
        # one under QL_BRANCH=rust. The other lanes still exercise full rollback.
        bootstrap = branch == "rust" and baseline.get("branch") != "rust"
        # On a version bump start from the verified previous native payload.
        # An online downgrade is forbidden. Never modify the image or the
        # channel, and never inject a fabricated version into the running panel.
        versions = [json.loads((folder / (label + ".json")).read_bytes())["version"]
                    for label in ("prior", "current")]
        # A stable develop build can outrank the next RC. In that case boot
        # the unmodified candidate, upgrade to the verified higher baseline
        # and prove the reverse request is rejected. Keep each index paired
        # with its actual archive. Never rewrite version or binding fields.
        reverse = precedence(versions[0]) > precedence(versions[1])
        if reverse:
            first, second = folder / "prior.json", folder / "current.json"
            first_data = first.read_bytes()
            first.write_bytes(second.read_bytes())
            second.write_bytes(first_data)
        forward = reverse or (versions[0] != versions[1] and branch != "rust")
        cid = docker("create", *flags, "-e", "QL_FORWARD=" + str(int(forward)), "-e", "QL_BRANCH=" + branch,
                     "-e", "QL_CHANNEL_BOOTSTRAP=" + str(int(bootstrap)),
                     "-e", "JWT_SECRET=" + secrets.token_hex(32), meta["image"])
        try:
            container, = json.loads(docker("inspect", cid))
            assert container["HostConfig"]["NetworkMode"] == "none"
            assert container["Image"] == meta["image"]
            volume, = container["Mounts"]
            assert volume["Type"] == "volume" and volume["Destination"] == "/ql/data"
            if forward and not reverse:
                old, = (prior / "upgrade").glob("*.tar.gz")
                assert hashlib.sha256(old.read_bytes()).hexdigest() == baseline["bundleSha256"]
                with tarfile.open(old, "r:gz") as bundle, tempfile.TemporaryDirectory() as staging:
                    for src, dest in (("static/build/qinglong-runtime-shadow", "bin/qinglong-server"),
                                      ("source/version.yaml", "version.yaml")):
                        member, = [m for m in bundle if m.name.removeprefix("./") == "qinglong/" + src]
                        assert member.isfile()
                        item = Path(staging) / Path(dest).name
                        item.write_bytes(bundle.extractfile(member).read())
                        if dest.startswith("bin/"):
                            assert hashlib.sha256(item.read_bytes()).hexdigest() == baseline["binarySha256"]
                            item.chmod(0o755)
                        docker("cp", str(item), cid + ":/ql/" + dest)
            docker("start", cid)
            docker("cp", str(folder), cid + ":/tmp/channel")
            docker("cp", str(Path(__file__).with_name("channel-guest.py")), cid + ":/tmp/test.py")
            for label, path in (("current", current), ("prior", prior)):
                if reverse:
                    path = prior if label == "current" else current
                archive, = (path / "upgrade").glob("*.tar.gz")
                docker("cp", str(archive), cid + ":/tmp/channel/" + label + ".tar.gz")
            for _ in range(120):
                if docker("inspect", "-f", "{{.State.Health.Status}}", cid) == "healthy":
                    break
                time.sleep(1)
            else:
                raise TimeoutError("panel start")
            result = json.loads(docker("exec", cid, "python3", "/tmp/test.py", timeout=2400))
            docker("exec", cid, "/ql/bin/qinglong-runtime-shadow", "--healthcheck")
            assert not json.loads(docker("inspect", "-f", "{{.State.OOMKilled}}", cid))
        finally:
            docker("rm", "-fv", cid)
        assert volume["Name"] not in docker("volume", "ls", "-q").splitlines()
        result.update(candidate=meta["revision"], baselineNewer=reverse, image=meta["image"], runner=arch, platform=meta["platform"],
                      sameArchitecture=runner == spec["Architecture"], removed=True)
        (output / (target + "-" + branch + ".json")).write_text(json.dumps(result, indent=2) + "\n")
        print(target, branch, [build["sourceCommit"] for build in result["history"]], flush=True)
