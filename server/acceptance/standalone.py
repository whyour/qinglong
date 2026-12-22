"""Exercise a pinned Rust panel image with a new anonymous data volume per case."""

import argparse
import hashlib
import json
import secrets
import subprocess as sp
import time
from pathlib import Path

cli = ["docker", "--context", "desktop-linux"]
cases = Path(__file__).resolve().parent / "cases"
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("image", type=Path, help="Metadata JSON from the standalone build")
parser.add_argument(
    "case",
    choices=[
        "workflows",
        "denials",
        "backpressure",
        "isolation",
        "mixed",
        "switch",
        "sources",
        "official",
    ],
)
parser.add_argument("output", type=Path)
parser.add_argument("--inventory", type=Path, help="JSON from route-inventory.cjs against develop")
parser.add_argument("--bundle", type=Path)
parser.add_argument("--memory", choices=[256, 512, 1024], type=int, default=1024)
parser.add_argument(
    "--online", action="store_true", help="Allow egress for official or sources only"
)
parser.add_argument("--branch", choices=["develop", "master"], default="develop")
args = parser.parse_args()
if not __debug__ or args.output.exists():
    parser.error("Use Python assertions and a new output path")
if args.online != (args.case in ("sources", "official")):
    parser.error("Only official and sources require --online")
if (args.case == "switch") != bool(args.bundle):
    parser.error("Only switch requires --bundle")


def desktop(*args, stdin=None):
    return sp.check_output([*cli, *args], text=True, input=stdin).strip()


assert desktop(
    "context", "inspect", "desktop-linux", "-f", "{{.Endpoints.docker.Host}}"
).startswith("unix://")
assert desktop("info", "-f", "{{.OperatingSystem}}") == "Docker Desktop"
meta = json.loads(args.image.read_text())
assert meta["role"] == "rust"
image = meta["image"]
spec = json.loads(desktop("image", "inspect", image))[0]
assert (
    spec["Id"] == image
    and spec["Config"]["Labels"]["org.opencontainers.image.revision"] == meta["revision"]
)
assert "QL_EXPERIMENTAL_SCRIPT_TASK=/usr/local/bin/task" in spec["Config"]["Env"]
label = "ql-small-" + secrets.token_hex(9)
record = dict(image=image, case=args.case, limitMiB=args.memory, ok=False, online=args.online)
env = dict(
    QL_ACCEPTANCE=label,
    JWT_SECRET=secrets.token_hex(36),
    TZ="UTC",
    BIND_HOST="0.0.0.0",
    QL_BRANCH=args.branch,
    NO_PROXY="*",
    no_proxy="*",
    npm_config_registry="http://127.0.0.1:18765/",
    npm_config_ignore_scripts="true",
    npm_config_fetch_retries="0",
    PIP_NO_INDEX="1",
    npm_config_global_dir="/tmp/ql-test-global",
    npm_config_store_dir="/tmp/ql-test-store",
)
for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "FTP_PROXY"]:
    env[key] = env[key.lower()] = ""
if args.case == "sources":
    del env["PIP_NO_INDEX"]
    env.update(
        npm_config_registry="https://registry.npmjs.org/",
        PIP_INDEX_URL="https://pypi.org/simple",
        PIP_ONLY_BINARY=":all:",
        PIP_NO_CACHE_DIR="1",
        PIP_RETRIES="1",
        PIP_DEFAULT_TIMEOUT="25",
    )
if args.bundle:
    stamp = json.loads(Path(str(args.bundle) + ".json").read_text())
    assert stamp["sourceCommit"] == meta["revision"] and stamp["size"] == args.bundle.stat().st_size
    with args.bundle.open("rb") as stream:
        assert hashlib.file_digest(stream, "sha256").hexdigest() == stamp["sha256"]
    env["QL_UPGRADE_FILE"] = "/ql/data/input.tar.gz"
    record["bundleSha256"] = stamp["sha256"]

prelude = "" if args.case == "workflows" else (cases / "common.py").read_text()
if args.case in ("workflows", "denials"):
    if not args.inventory:
        parser.error("Pass --inventory for workflows or denials")
    inventory = json.loads(args.inventory.read_text())
    pairs = [(v["method"], v["path"]) for v in inventory]
    assert len(pairs) == len(set(pairs)) and all(p.startswith("/api/") for _, p in pairs)
    # Do not send mutating requests to the five public bootstrap endpoints.
    public = {
        "GET /api/system",
        "GET /api/health",
        "POST /api/user/login",
        "PUT /api/user/init",
        "PUT /api/user/two-factor/login",
    }
    if args.case == "denials":
        routes = [v for v in pairs if " ".join(v) not in public]
        prelude += "\nroutes=" + repr(routes)
    else:
        upgrade = {
            "PUT /api/system/update",
            "PUT /api/system/update-check",
            "GET /api/system/update-status",
            "PUT /api/update/system",
        }
        prelude += "\nexpected_routes=" + repr({" ".join(v) for v in pairs} - upgrade)

payload = prelude + "\n" + (cases / (args.case + ".py")).read_text()
args.output.parent.mkdir(exist_ok=True, parents=True)
limit = f"{args.memory}m"
cid = desktop(
    "run",
    "-d",
    "--platform",
    meta["platform"],
    "--pull=never",
    "--network=" + ("bridge" if args.online else "none"),
    "--cpus=1",
    "--memory=" + limit,
    "--memory-swap=" + limit,
    "--label",
    "ql.run=" + label,
    *(v for k, val in env.items() for v in ("-e", k + "=" + val)),
    image,
)
record["cid"] = cid
try:
    info = json.loads(desktop("inspect", cid))[0]
    assert (
        info["Image"] == image
        and info["HostConfig"]["Memory"]
        == info["HostConfig"]["MemorySwap"]
        == args.memory * 2**20
    )
    assert (
        len(info["Mounts"]) == 1
        and info["Mounts"][0]["Type"] == "volume"
        and info["Mounts"][0]["Destination"] == "/ql/data"
    )
    record["volume"] = info["Mounts"][0]["Name"]
    for _ in range(60):
        time.sleep(1)
        if desktop("inspect", "-f", "{{.State.Health.Status}}", cid) == "healthy":
            break
    else:
        raise TimeoutError("healthcheck")
    assert (
        desktop("exec", cid, "sha256sum", "/ql/bin/qinglong-runtime-shadow").split()[0]
        == meta["binarySha256"]
    )
    if args.bundle:
        desktop("cp", str(args.bundle.resolve()), cid + ":/ql/data/input.tar.gz")
    out = desktop(
        "exec",
        "-i",
        "-e",
        "QL_TEST_PASS=" + secrets.token_hex(10) + "Ab1",
        cid,
        "python3",
        "-I",
        "-",
        args.case,
        stdin=payload,
    )
    record["result"] = json.loads(out)
    record["events"] = desktop("exec", cid, "cat", "/sys/fs/cgroup/memory.events")
    record["peakMiB"] = int(desktop("exec", cid, "cat", "/sys/fs/cgroup/memory.peak")) / 2**20
    record["ok"] = bool(record["result"]["ok"]) and "oom_kill 0" in record["events"]
finally:
    if desktop("inspect", "-f", '{{index .Config.Labels "ql.run"}}', cid) == label:
        desktop("rm", "-fv", cid)
        record["removed"] = record.get("volume") not in desktop("volume", "ls", "-q").splitlines()
    args.output.write_text(json.dumps(record, indent=2) + "\n")
if not record["ok"] or not record.get("removed"):
    raise SystemExit(f"{args.case} failed: {args.output}")
print(args.case, "passed")
