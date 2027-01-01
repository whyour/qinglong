"""Run in a disposable Linux environment, with two npm prefixes and no network."""
import hashlib
import json
import os
from pathlib import Path
import secrets
import shutil
import signal
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.request
from contextlib import contextmanager


def api(route, method="GET", body=None, token=None):
    headers = {"Content-Type": "application/json", "x-platform": "desktop"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(
        "http://127.0.0.1:15990/api/" + route,
        json.dumps(body).encode() if body is not None else None,
        headers, method=method,
    )
    with urllib.request.urlopen(req, timeout=5) as response:
        value = json.load(response)
    if value["code"] != 200:
        raise RuntimeError((route, value["code"]))
    return value.get("data")


@contextmanager
def running(package, env, native):
    launch = ["bash", "shell/start.sh"] if native else [
        "bash", "-ec", ". shell/share.sh; import_config; fix_config; exec node static/build/app.js"
    ]
    with (Path(env["HOME"]) / "panel.log").open("wb") as log:
        process = subprocess.Popen(launch, env=env, cwd=package, stdout=log, stderr=log, start_new_session=True)
        try:
            for _ in range(200):
                if process.poll() is not None:
                    raise RuntimeError("panel exited before readiness")
                try:
                    health = api("health")
                    if health["status"] == "ok":
                        break
                except (OSError, RuntimeError):
                    pass
                time.sleep(0.2)
            else:
                raise TimeoutError("health")
            build = health["build"]
            print("ready", build["version"], build["sourceCommit"], flush=True)
            if native:
                pin = json.loads((package / "package.json").read_text())["qinglong"]
                assert all(pin[k] == build[k] for k in ["version", "sourceCommit", "backendSha256"])
                assert Path(f"/proc/{process.pid}/exe").resolve().name == "qinglong-runtime-shadow"
            else:
                assert build["version"] == json.loads((package / "package.json").read_text())["version"]
            yield
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=20)
                except subprocess.TimeoutExpired:
                    os.killpg(process.pid, signal.SIGKILL)
                    process.wait()
                    raise
            if sys.exc_info()[0]:
                print("panel log", log.name, flush=True)


def exercise(tmp, legacy, native):
    home = tmp / "home"
    home.mkdir()
    data = tmp / "data"
    db = data / "db/database.sqlite"
    current = tmp / "current"
    old = tmp / "old/node_modules/@whyour/qinglong"
    new = tmp / "new/node_modules/@whyour/qinglong"
    for src, dest in [(legacy, tmp / "old"), (native, tmp / "new")]:
        shutil.copytree(src, dest, symlinks=True)
    current.symlink_to(old)
    nonce = secrets.token_hex(12)
    credentials = {"username": "npm_verify", "password": "Test_" + nonce + "!"}
    settings = "BIND_HOST=127.0.0.1\nBIND_HOST_GRPC=127.0.0.1\nBACK_PORT=15990\nGRPC_PORT=15991\nJWT_SECRET=" + secrets.token_hex(48) + "\n"
    settings += "CORS_ORIGIN=https://allowed.example\nQL_BRANCH=rust\nDeployEnv=production\n"
    (old / ".env").write_text(settings)
    env = dict(HOME=str(home), QL_DATA_DIR=str(data), NODE_ENV="production", QL_CONTAINER="false",
               QL_SCHEDULER="node", SHELL="/bin/bash", PATH="/usr/local/bin:/usr/bin:/bin")
    config = data / "config/config.sh"
    scripts = {
        "js": "console.log('npm-ok-js')\n",
        "ts": "const answer: number = 42; console.log('npm-ok-ts',answer)\n",
        "py": "print('npm-ok-py')\n",
        "sh": "echo npm-ok-sh\n",
    }
    # 2.24 predates the ts-node fallback. Carry a user-owned project through
    # both switches. 2.25 and its Rust candidate must work without it.
    tsconfig = data / "scripts/tsconfig.json"
    project = '{"compilerOptions":{"module":"commonjs","moduleResolution":"node"}}'
    if not (old / "tsconfig.json").exists():
        tsconfig.parent.mkdir(parents=True)
        tsconfig.write_text(project)
    marker = data / "npm-executed"
    command = "task npm-count.js now"
    job_script = data / "scripts/npm-count.js"
    job_code = f"require('node:fs').appendFileSync({json.dumps(str(marker))}, '{nonce}\\n');"
    variables = {"NPM_CHECK": nonce}

    def switch(action, denied=None):
        previous = current.resolve()
        result = subprocess.run(["python3", "-I", new / "switch.py", action, current], env=env,
                                capture_output=True, text=True, timeout=45)
        if denied:
            assert result.returncode and denied in result.stderr and previous == current.resolve(), result.stderr
            print("blocked", action, denied, flush=True)
        else:
            assert result.returncode == 0, result.stderr
            print(result.stdout.strip(), flush=True)

    for index, rust in enumerate([False, True, False]):
        package = current.resolve()
        assert package == (new if rust else old)
        assert (package / ".env").read_text() == settings
        assert (old / ".env").read_text() == settings
        runtime = dict(env, QL_DIR=str(package), PATH=str(package.parents[1] / ".bin") + ":" + env["PATH"])
        if rust:
            # This is the first supervised, exclusive cold start from an older
            # Node plan. Do not persist this option on service restarts.
            runtime["QL_RUST_NODE_TAKEOVER"] = "offline"
        else:
            runtime.update(BACK_PORT="15990", GRPC_PORT="15991", QlPort="15990", QlGrpcPort="15991")
        with running(package, runtime, rust):
            if rust:
                for origin in ["https://allowed.example", "https://other.example"]:
                    req = urllib.request.Request(
                        "http://127.0.0.1:15990/api/user/login",
                        headers={"Origin": origin, "Access-Control-Request-Method": "POST"},
                        method="OPTIONS",
                    )
                    with urllib.request.urlopen(req, timeout=5) as response:
                        expected_origin = origin if origin == "https://allowed.example" else None
                        assert response.headers.get("Access-Control-Allow-Origin") == expected_origin
                assert api("system")["branch"] == "rust"
                print("CORS allow-list and branch from .env ok", flush=True)
            if not index:
                api("user/init", "PUT", credentials)
            token = api("user/login", "POST", credentials)["token"]
            assert api("user", token=token)["username"] == credentials["username"]
            if not index:
                config.write_bytes(config.read_bytes() + f"\n# retained {nonce}\n".encode())
                for ext, text in scripts.items():
                    (data / f"scripts/verify.{ext}").write_text(text)
                job_script.write_text(job_code)
                expected = hashlib.sha256(config.read_bytes()).digest()
                cron = api("crons", "POST", dict(name="npm compatibility", command=command, schedule="0 0 1 1 *"), token)
            if rust:
                variables["NPM_RUST_WRITE"] = nonce
            if index < 2:
                api("envs", "POST", [dict(name=list(variables)[-1], value=nonce)], token)
            observed = {x["name"]: x["value"] for x in api("envs", token=token)}
            assert variables.items() <= observed.items()
            assert api(f"crons/{cron['id']}", token=token)["command"] == command
            assert hashlib.sha256(config.read_bytes()).digest() == expected
            if not (old / "tsconfig.json").exists():
                assert tsconfig.read_text() == project
            for ext, text in scripts.items():
                assert (data / f"scripts/verify.{ext}").read_text() == text
                result = subprocess.run(["task", f"verify.{ext}", "now"], cwd=home, capture_output=True,
                                        env=dict(runtime, real_time="true", no_delay="true"),
                                        text=True, timeout=35)
                if result.returncode or f"npm-ok-{ext}" not in result.stdout:
                    (home / "task.log").write_text(result.stdout + result.stderr)
                    raise RuntimeError(f"task {ext} failed")
            print("auth, envs, config, cron and JS/TS/Python/Shell ok", flush=True)
            assert job_script.read_text() == job_code
            api("crons/run", "PUT", [cron["id"]], token)
            for _ in range(160):
                if marker.exists() and len(marker.read_text().splitlines()) >= index + 1:
                    if api(f"crons/{cron['id']}", token=token)["status"] == 1:
                        break
                time.sleep(0.25)
            else:
                raise TimeoutError("cron completion")
            assert marker.read_text().splitlines() == [nonce] * (index + 1)
            if index < 2:
                switch("rollback" if rust else "activate", "database is in use")
        if index == 0:
            switch("activate")
        if rust:
            subprocess.run(["bash", "shell/start.sh", "drain"], cwd=new, env=runtime, check=True, timeout=60)
            dbh = sqlite3.connect(db)
            with dbh:
                dbh.execute("UPDATE Crontabs SET status=3 WHERE id=?", (cron["id"],))
            dbh.close()
            switch("rollback", "work remains")
            dbh = sqlite3.connect(db)
            with dbh:
                dbh.execute("UPDATE Crontabs SET status=1 WHERE id=?", (cron["id"],))
            dbh.close()
            (new / ".env").write_text(settings + "# changed\n")
            switch("rollback", "differing .env")
            (new / ".env").write_text(settings)
            for path in (old / "static/build/app.js", new / "package.json"):
                original = path.read_bytes()
                try:
                    path.write_bytes(original + b"\n")
                    switch("rollback", "installation changed")
                finally:
                    path.write_bytes(original)
            switch("rollback")
    with sqlite3.connect(db) as dbh:
        assert dbh.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
    print("PASS round trip, same DB, exactly 3 executions, integrity_check ok", flush=True)


if __name__ == "__main__":
    if not __debug__ or os.environ.get("QL_NPM_TEST_ISOLATED") != "1":
        sys.exit("Only run inside an isolated environment with disposable npm prefixes")
    with tempfile.TemporaryDirectory() as directory:
        exercise(Path(directory), Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve())
