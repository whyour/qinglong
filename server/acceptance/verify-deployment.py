"""Exercise the exact candidate without a host port, external network or real volume."""
import json
import os
import secrets
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path


image, target = sys.argv[1:]
assert target in ("x64-glibc", "x64-musl") and image.startswith("sha256:")
limits = ["--pull=never", "--network=none", "--cpus=1", "--memory=1g", "--memory-swap=1g"]
account = {"username": "fixture", "password": secrets.token_hex(16) + "Aa9!"}


def docker(*args, stdin=None):
    return subprocess.check_output(["docker", *args], text=True, input=stdin, timeout=100).strip()


def helper(*args):
    return docker("run", "--rm", *limits, "--user=0", "-v", f"{root}:/fixture",
                  "--entrypoint", "/bin/sh", image, "-ec", *args)


def check_startup(cid, name, failure):
    logs = subprocess.check_output(["docker", "logs", cid], text=True, stderr=subprocess.STDOUT)
    assert account["password"] not in logs and account["username"] not in logs
    zh = name in ("demo", "escape")
    ready = "青龙面板启动成功" if zh else "Qinglong ready in"
    assert logs.count("正在启动青龙面板 v" if zh else "Starting Qinglong v") == 1, name
    if failure:
        assert failure in logs and "[  ERROR]" in logs, name
        assert "青龙面板启动成功" not in logs and "Qinglong ready in" not in logs
        assert ("预置账号无效" if zh else "Account data is incomplete") in logs
        return
    database = ("数据库初始化完成", "数据库检查及迁移完成") if zh else (
        "Database initialized", "Database checks and migrations complete")
    assert sum(logs.count(label) for label in database) == 1, name
    mode = "调度器已就绪" if zh else "Scheduler ready"
    if name in ("demo", "projected"):
        assert mode not in logs
        mode = "演示模式，已禁用任务调度与执行" if zh else "Demo mode, scheduling and task execution disabled"
    listener = "HTTP 服务已监听" if zh else "HTTP listening on"
    assert logs.count(ready) == 1 and logs.index(listener) < logs.index(mode) < logs.index(ready), name
    assert ("Qinglong ready in" if zh else "青龙面板启动成功") not in logs


@contextmanager
def panel(name, *args, failure=None):
    print("checking", name, flush=True)
    # Demo takes the language from .env. The proxy overrides the same file.
    lang = [] if name == "demo" else ["-e", "QL_LANG=" + ("zh" if name == "escape" else "en")]
    cid = docker("run", "-d", *limits, *lang, "-v", f"{root / name}:/ql/data", *args, image)
    try:
        for _ in range(75):
            state = json.loads(docker("inspect", "-f", "{{json .State}}", cid))
            if not state["Running"]:
                if not failure:
                    logs = subprocess.check_output(["docker", "logs", cid], text=True, stderr=subprocess.STDOUT)
                    if "cannot verify exclusive panel database access" in logs:
                        raise AssertionError(f"{name}: cannot establish exclusive database access")
                    raise AssertionError(f"{name}: panel exited with code {state['ExitCode']}")
                assert state["ExitCode"], name
                break
            if state["Health"]["Status"] == "healthy":
                assert failure is None, name
                break
            time.sleep(1)
        else:
            raise RuntimeError("startup timeout: " + name)
        check_startup(cid, name, failure)
        yield cid
    finally:
        docker("stop", "-t", "12", cid)
        docker("rm", "-v", cid)


def check(cid, scenario, previous=""):
    script = Path(__file__).with_name("deployment-guest.py").read_text()
    return docker("exec", "-i", cid, "python3", "-I", "-", scenario,
                  stdin="account, previous = " + repr((account, previous)) + "\n" + script)


with tempfile.TemporaryDirectory() as temp:
    root = Path(temp)
    try:
        for name in ("normal", "demo", "proxy", "escape", "projected"):
            (root / name / "config").mkdir(parents=True)
        seed = root / "account"
        seed.write_text(json.dumps(account))
        env = root / "settings"
        env.write_text("QL_LANG=zh\nDeployEnv=demo\nCORS_ORIGIN=https://one.example\n"
                       "LOG_LEVEL=$(touch /tmp/unexpected)\nQL_RUST_BIN=/missing\n")
        seed_mount = f"{seed}:/ql/data/config/auth.json:ro"
        settings = f"{env}:/ql/.env:ro"
        with panel("normal", "-v", seed_mount) as cid:
            token = check(cid, "normal")
        seed.write_text(json.dumps(dict(account, username="changed")))
        with panel("normal", "-v", seed_mount) as cid:
            token = check(cid, "normal")
        helper("rm /fixture/normal/db/keyv.sqlite")
        docker("run", "--rm", *limits, "-v", f"{root / 'normal'}:/input:ro",
               "--entrypoint", "/ql/bin/qinglong-server", image, "--preflight-volume", "/input")
        helper("test ! -e /fixture/normal/db/keyv.sqlite")
        with panel("normal", "-v", seed_mount) as cid:
            check(cid, "recover", token)
        helper("""python3 - <<'SQL'
import sqlite3
db = sqlite3.connect('/fixture/normal/db/keyv.sqlite')
db.execute("UPDATE keyv SET value=json_set(value,'$.value.username','other') WHERE key='keyv:authInfo'")
db.commit()
db.close()
SQL""")
        with panel("normal", failure="inconsistent account snapshots"):
            pass
        seed.write_text(json.dumps(account))
        (root / "config.sh").write_text("export LegacySetting=retained\n")
        # Match failed legacy starts that left two zero-length database files.
        # The failed panel, not the host runner, owns both inodes. F_SETLEASE
        # must still verify exclusive access with Docker's default capabilities.
        helper("mkdir /fixture/demo/db && touch /fixture/demo/db/database.sqlite /fixture/demo/db/keyv.sqlite")
        with panel("demo", "-v", seed_mount, "-v", settings,
                   "-v", f"{root}/config.sh:/ql/data/config/config.sh:ro") as cid:
            check(cid, "demo")
        config = root / "projected/config"
        (config / "..version").mkdir()
        (config / "..version/account").write_text(json.dumps(account))
        (config / "..data").symlink_to("..version")
        (config / "auth.json").symlink_to("..data/account")
        with panel("projected", "-e", "DeployEnv=demo") as cid:
            check(cid, "projected")
        (root / "escape/config/auth.json").symlink_to("/tmp/account")
        with panel("escape", "-v", f"{seed}:/tmp/account:ro", failure="unsafe account file"):
            pass
        (root / "scripts").mkdir()
        (root / "config").mkdir()
        (root / "config/auth.json").write_text(json.dumps(account))
        (root / "scripts/legacy.py").write_text("print(42)\n")
        user = []
        if target == "x64-glibc":
            helper("chown -R 5432:5432 /fixture/proxy /fixture/scripts /fixture/config")
            user = ["--user=5432:5432"]
        with panel("proxy", *user, "-v", f"{root}/scripts:/ql/data/scripts",
                   "-v", f"{root}/config:/ql/data/config", "-v", settings,
                   "-e", "DeployEnv=production", "-e", "QlBaseUrl=/panel/",
                   "-e", "QlPort=8101", "-e", "QL_TRUST_PROXY=1") as cid:
            check(cid, "proxy")
            if user:
                assert docker("exec", cid, "id", "-u") == "5432"
        print(target, "deployment checks passed")
    finally:
        helper(f"chown -Rh {os.getuid()}:{os.getgid()} /fixture")
