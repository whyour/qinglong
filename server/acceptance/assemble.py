"""Add the Debian crontab reader and editor launcher to a local standalone image."""
import hashlib, json, sys, secrets, subprocess as sp
from pathlib import Path

src, file, dest = map(Path, sys.argv[1:])
base = json.loads(src.read_text())
cli = ["docker", "--context", "desktop-linux"]


def d(*args):
    return sp.check_output(cli + list(args), text=True).strip()


assert (
    __debug__
    and base["role"] == "rust"
    and d("context", "inspect", "desktop-linux", "-f", "{{.Endpoints.docker.Host}}").startswith(
        "unix://"
    )
    and d("info", "--format", "{{.OperatingSystem}}") == "Docker Desktop"
    and not dest.exists()
)
assert d("image", "inspect", "-f", "{{.Id}}", base["tag"]) == base["image"]
tag = base["tag"] + "-cli-" + secrets.token_hex(3)
sp.run(
    cli
    + [
        "build",
        "--pull=false",
        "--platform",
        base["platform"],
        "--build-arg",
        "PANEL_IMAGE=" + base["tag"],
        "-t",
        tag,
        "-",
    ],
    input=file.read_bytes(),
    check=True,
)
out = json.loads(d("image", "inspect", tag))[0]
assert out["Config"]["Healthcheck"] == base["healthcheck"]
assert "QL_EXPERIMENTAL_SCRIPT_TASK=/usr/local/bin/task" in out["Config"]["Env"]
view = d(
    "run",
    "--platform",
    base["platform"],
    "--network=none",
    "--pull=never",
    "--rm",
    "--no-healthcheck",
    "--label",
    "ql.session=ql-3z4a4n6r",
    "--entrypoint",
    "sh",
    out["Id"],
    "-ec",
    "sha256sum /ql/bin/qinglong-runtime-shadow /ql/static/dist/index.html /usr/bin/crontab;cat /usr/share/doc/cron/version /usr/share/doc/cron/package.sha256;test ! -e /usr/sbin/cron",
).splitlines()
assert view[0].split()[0] == base["binarySha256"] and view[1].split()[0] == base["indexSha256"]
record = dict(
    base,
    tag=tag,
    image=out["Id"],
    bytes=out["Size"],
    assembledFrom=base["image"],
    packagingSha256=hashlib.sha256(file.read_bytes()).hexdigest(),
    cli=view[2:],
)
dest.write_text(json.dumps(record, indent=2) + "\n")
print(tag, out["Id"], out["Size"])
