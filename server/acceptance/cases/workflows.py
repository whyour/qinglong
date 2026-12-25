# Invoked via standalone.py with expected_routes from the reference router.
# An HTTP success is necessary but not sufficient: verify persisted effects,
# process changes, webhook reception and the backup contents after restart.
import http.client, json, time, os, threading, hashlib, base64, struct, hmac, re, sqlite3, io, tarfile, traceback, urllib.parse as url
from pathlib import Path
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

assert (
    __debug__
    and Path("/.dockerenv").is_file()
    and os.environ["QL_ACCEPTANCE"].startswith("ql-small-")
)
root = Path("/ql/data")
db = sqlite3.connect(
    "file:/ql/data/db/database.sqlite?mode=ro", uri=True, isolation_level=None, timeout=3
)
calls = []
bad = {}
steps = []
token = ""
cred = dict(username="isolated", password=os.environ["QL_TEST_PASS"])


def attempt(fn):
    try:
        fn()
        steps.append(fn.__name__)
    except Exception as e:
        bad[fn.__name__] = [type(e).__name__, traceback.extract_tb(e.__traceback__)[-1].lineno]
    return fn


def req(path, body=None, method="GET", expected=200, upload=None, raw=False, templ=None):
    global token
    c = http.client.HTTPConnection("127.0.0.1", 5700, timeout=40)
    headers = {"Content-Type": "application/json", "X-Platform": "desktop"}
    if token:
        headers["Authorization"] = "Bearer " + token
    b = json.dumps(body) if body is not None else None
    if upload:
        key, f, kind, blob = upload
        b = (
            (
                f'--fixture100\r\nContent-Disposition: form-data; name="{key}"; filename="{f}"\r\nContent-Type: {kind}\r\n\r\n'
            ).encode()
            + blob
            + b"\r\n--fixture100--\r\n"
        )
        headers["Content-Type"] = "multipart/form-data; boundary=fixture100"
    route = templ or path.split("?")[0]
    route = re.sub(r"/instances/[^/]+/stop", "/instances/:instanceId/stop", route)
    route = (
        re.sub(r"/refresh/[\w-]+$", "/refresh/:id", route)
        if not route.endswith("/active")
        else route
    )
    route = re.sub(r"/\d+(?=/|$)", "/:id", route)
    rec = dict(key=method + " /api/" + route, passed=False)
    calls.append(rec)
    try:
        c.request(method, "/api/" + path, b, headers)
        r = c.getresponse()
        if path == "system/command-run" and r.getheader("ql-task-pid"):
            pid = int(r.getheader("ql-task-pid"))
            time.sleep(0.4)
            U("system/command-stop", dict(command=body["command"], pid=pid))
            s = r.read()
            rec.update(http=r.status, bytes=len(s), passed=r.status == 200 and pid > 1 and bool(s))
            return pid
        s = r.read()
        if (
            path in ("system/config/node-mirror", "system/config/linux-mirror", "system/log")
            and r.status == 200
            and not r.getheader("content-type", "").startswith("application/json")
        ):
            rec.update(http=r.status, bytes=len(s), passed=True, kind="stream")
            return s
        rec.update(http=r.status, bytes=len(s))
        if raw and r.status == 200:
            rec["passed"] = len(s) > 0 and not r.getheader("content-type", "").startswith(
                "application/json"
            )
            return s
        try:
            j = json.loads(s)
        except ValueError:
            j = {}
        code = j.get("code")
        d = j.get("data")
        rec.update(code=code, shape=list(d)[:15] if type(d) == dict else type(d).__name__)
        rec["passed"] = (r.status == 200 and code == expected) or (
            expected != 200 and r.status == expected
        )
        if not rec["passed"] and route not in ("user/login", "auth/token", "user/two-factor/login"):
            rec["msg"] = str(j.get("message", ""))[:120].replace(cred["password"], "***")
        return j if path.endswith("/entries") else d
    except Exception as e:
        rec.update(error=type(e).__name__)
        return None
    finally:
        c.close()


G = req


def U(p, b={}, **kw):
    return req(p, b, "PUT", **kw)


def P(p, b={}, **kw):
    return req(p, b, "POST", **kw)


def D(p, b={}):
    return req(p, b, "DELETE")


def until(f, n=60):
    for i in range(n):
        x = f()
        if x:
            return x
        time.sleep(0.15)
    raise TimeoutError()


def idx(d):
    return (d[0] if isinstance(d, list) else d)["id"]


assert not G("system")["isInitialized"]
U("user/init", cred)
token = P("user/login", cred)["token"]
assert G("user")["username"] == "isolated" and G("health")["status"] == "ok"


@attempt
def apps():
    a = "apps"
    app = P(a, dict(name="itest", scopes=["crons"]))
    i = idx(app)
    U(a, dict(id=i, name="second", scopes=["crons", "envs"]))
    k = U(f"apps/{i}/reset-secret")
    item = next(r for r in G(a) if r["id"] == i)
    assert item["name"] == "second"
    oauth = G("auth/token?" + url.urlencode({n: item[n] for n in ["client_id", "client_secret"]}))
    D(a, [i])
    assert oauth["token"] and all(r["id"] != i for r in G(a))


@attempt
def envs():
    a = "envs"
    new = P(a, [dict(name="A0", value="one"), dict(name="A1", value="two")])
    i = idx(new)
    U(a, dict(id=i, name="A0", value="three"))
    for op in ("disable", "enable", "pin", "unpin"):
        U(a + "/" + op, [i])
    labels = dict(ids=[i], labels=["marked"])
    P(a + "/labels", labels)
    assert "marked" in G(f"envs/{i}")["labels"]
    D(a + "/labels", labels)
    U(f"envs/{i}/move", dict(fromIndex=0, toIndex=1))
    U(a + "/name", dict(ids=[i], name="AFTER"))
    P(
        a + "/upload",
        upload=("env", "env.json", "application/json", b'{"name":"A2","value":"four"}'),
    )
    assert G(f"envs/{i}")["name"] == "AFTER"
    D(a, [x["id"] for x in new])
    assert any(v["name"] == "A2" for v in G(a))


@attempt
def configs():
    G("configs/samples")
    G("configs/files")
    G("configs/config.sh", expected=410, templ="configs/:file")
    value = 'export SHADOW_TEST="1"\n'
    P("configs/save", dict(name="task_before.sh", content=value))
    assert value in str(G("configs/detail?path=task_before.sh"))


@attempt
def views():
    a = "crons/views"
    ids = [idx(P(a, dict(name=k))) for k in ["A", "B"]]
    i = ids[-1]
    U(a, dict(id=i, name="updated", filters=[], sorts=[]))
    for op in ("disable", "enable"):
        U(a + "/" + op, [i])
    U(a + "/move", dict(id=i, fromIndex=1, toIndex=0))
    v = G(a)
    D(a, ids)
    assert "updated" in str(v) and not any(x.get("name") == "updated" for x in G(a))


@attempt
def crons():
    a = "crons"
    s = "0 0 1 1 *"
    G(a + "/preview?" + url.urlencode(dict(schedule=s)))
    __import__("subprocess").run(
        ["crontab", "-"], input=b"2 1 1 1 * echo imported\n2 1 1 1 * echo imported\n", check=True
    )
    G(a + "/import")
    G(a + "/import")
    assert db.execute("SELECT count(*) FROM Crontabs WHERE command='echo imported'").fetchone() == (
        1,
    )
    assert not db.execute("SELECT count(*) FROM Crontabs WHERE command LIKE '%/.pulse-%'").fetchone()[0]
    spool = Path("/etc/crontabs/root")
    if spool.exists() and "Qinglong Rust managed pulse spool" in spool.read_text():
        assert "echo imported" not in spool.read_text()
    payload = dict(name="test-stop", command="echo START; sleep 15", schedule=s)
    i = idx(P(a, payload))
    payload.update(name="Stop", id=i)
    U(a, payload)
    for op in ("disable", "enable", "pin", "unpin"):
        U(a + "/" + op, [i])
    labels = dict(ids=[i], labels=["ok"])
    P(a + "/labels", labels)
    D(a + "/labels", labels)
    G(a + "?page=1&size=5")
    base = "crons/" + str(i)
    assert G(base)["name"] == "Stop"
    U(a + "/run", [i])
    until(
        lambda: db.execute(
            "select count(*) from CronTriggers where cron_id=? and state='running'", (i,)
        ).fetchone()[0]
    )
    time.sleep(0.35)
    G(base + "/instances")
    G(base + "/triggers")
    P(base + "/instances/" + str(G(base + "/instances")[0]["id"]) + "/stop")
    U(a + "/stop", [i])
    U(a + "/status", dict(ids=[i], status="1"))
    P("dashboard/record", dict(ref_id=i, code=0, elapsed="1.2"))
    G(base + "/daily-results")
    G(base + "/logs")
    G(base + "/log")
    log = db.execute("select log_path from Crontabs where id=?", (i,)).fetchone()[0]
    G(a + "/detail?" + url.urlencode(dict(log_path=log or "test.log")))
    D(a, [i])


@attempt
def stats():
    for (
        path
    ) in "overview schedule-anomalies failures successes trend top-time top-count runtime labels system".split():
        G(
            "dashboard/"
            + path
            + ("?source=panel&kind=missing&at=1&live=true" if path == "schedule-anomalies" else "")
        )


@attempt
def config():
    a = "system/config"
    G(a)
    for prop, v in dict(
        logRemoveFrequency=28,
        cronConcurrency=4,
        dependenceProxy="",
        nodeMirror="http://127.0.0.1:18765/",
        pythonMirror="https://pypi.org/simple",
        linuxMirror="",
        timezone="Asia/Shanghai",
        lang="zh",
        panelTitle="Verification",
        globalSshKey="",
    ).items():
        U(a + "/" + re.sub("[A-Z]", lambda m: "-" + m[0].lower(), prop), {prop: v})
    U(a + "/dependence-clean", dict(type="node"))
    G("system/client-ip/config")
    U("system/client-ip/config", dict(trustProxy="loopback"))
    G("system/client-ip/diagnose")
    assert "Verification" in str(G(a))


@attempt
def maintenance():
    G("system/log")
    G("system/notify-log")
    D("system/log")
    a = "system/storage-retention/"
    U(a + "config", dict(runningInstanceRetentionDays=14, cronStatRetentionDays=45))
    policy = dict(runningInstanceRetentionDays=14, cronStatRetentionDays=45)
    P(a + "preview", policy)
    P(a + "cleanup", dict(**policy, confirmation="CLEAN"))


@attempt
def command():
    (root / "scripts/teststop.sh").write_text("echo HELLO; sleep 16\n")
    cmd = "task teststop.sh"
    pid = U("system/command-run", dict(command=cmd))
    assert pid > 1


# Serve only the synthetic pnpm package over loopback.
name = "ql-offline-fixture"
version = "1.0.0"
data = io.BytesIO()
code = b"module.exports = 3145;"
with tarfile.open(mode="w:gz", fileobj=data) as archive:
    for f, b in [
        ("package.json", json.dumps(dict(name=name, version=version, main="index.js")).encode()),
        ("index.js", code),
    ]:
        info = tarfile.TarInfo("package/" + f)
        info.size = len(b)
        archive.addfile(info, io.BytesIO(b))
package = data.getvalue()
registry = "http://127.0.0.1:18765/"
dist = dict(tarball=registry + "fixture.tgz", shasum=hashlib.sha1(package).hexdigest())
manifest = json.dumps(
    {
        "name": name,
        "dist-tags": {"latest": version},
        "versions": {version: dict(name=name, version=version, dist=dist)},
    }
).encode()
hits = []


class FixtureServer(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.path.startswith("/slowcase"):
            time.sleep(3)
        if self.path not in ("/" + name, "/fixture.tgz"):
            self.send_error(404)
            return
        hits.append(self.path)
        body = manifest if self.path == "/" + name else package
        self.send_response(200)
        self.send_header(
            "Content-Type", "application/json" if body == manifest else "application/octet-stream"
        )
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


server = ThreadingHTTPServer(("127.0.0.1", 18765), FixtureServer)
threading.Thread(target=server.serve_forever, daemon=True).start()


@attempt
def dependency():
    a = "dependencies"
    G(a)

    def wait(id, state):
        return until(
            lambda: db.execute("select status from Dependences where id=?", (id,)).fetchone()
            == state,
            130,
        )

    i = idx(P(a, [dict(name=name, type=0)]))
    wait(i, (1,))
    assert G(a + "/" + str(i))["status"] == 1
    U(a, dict(id=i, type=0, name=name, remark="marked"))
    wait(i, (1,))
    U(a + "/reinstall", [i])
    wait(i, (1,))
    j = P(a + "/refresh", dict(type="nodejs"))["id"]
    G(a + "/refresh/active")
    until(lambda: G(a + "/refresh/" + str(j))["state"] == "completed")
    D(a, [i])
    wait(i, None)
    running, waiting = P(a, [dict(name=x, type=0) for x in ("slowcase", "neverinstall")])
    U(a + "/cancel", [waiting["id"]])
    wait(waiting["id"], (7,))
    D(a + "/force", [waiting["id"]])
    wait(waiting["id"], None)
    assert "/fixture.tgz" in hits


@attempt
def scripts():
    p = "scripts"
    file = "itest.sh"
    b = dict(filename=file, path="")
    one = "echo 123\n"
    two = "echo 456\n"
    P(p, dict(**b, content=one))
    G(p)
    G(p + "/" + file, expected=410, templ="scripts/:file")
    G(p + "/detail?file=" + file)
    entries = G(p + "/entries")
    P(p + "/entries/check", entries["versions"])
    U(p, dict(**b, content=two))
    assert (root / "scripts" / file).read_text() == two
    assert P(p + "/download", b, raw=True) == two.encode()
    query = "?filename=" + file
    v = G(p + "/history" + query)["versions"][-1]
    assert G(p + "/history/detail" + query + "&id=" + str(v["id"]))["version"]["content"] == one
    U(
        p + "/history/restore",
        dict(filename=file, id=v["id"], expectedHash=hashlib.sha256(two.encode()).hexdigest()),
    )
    assert (root / "scripts" / file).read_text() == one
    pid = U(p + "/run", dict(**b, content="echo start; sleep 25"))
    assert pid > 1
    time.sleep(0.36)
    U(p + "/stop", dict(**b, pid=pid))
    U(p + "/rename", dict(**b, newFilename="renamed.sh"))
    assert (root / "scripts/renamed.sh").exists()
    D(p, dict(filename="renamed.sh", type="file"))
    assert not (root / "scripts/renamed.sh").exists()


@attempt
def logs():
    p = "logs"
    f = "logcheck.log"
    (root / "log" / f).write_text("log-visible\n")
    G(p)
    G(p + "/" + f, expected=410, templ="logs/:file")
    entry = G(p + "/entries")
    P(p + "/entries/check", entry["versions"])
    G(p + "/detail?file=" + f)
    assert P(p + "/download", dict(filename=f, path=""), raw=True) == b"log-visible\n"
    D(p, dict(filename=f, type="file", path=""))
    assert not (root / "log" / f).exists()


hits = []


class Sink(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("content-length", "0")))
        hits.append("delivered" if b"notice123" in body else "post")
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b'{"code":200}')

    def do_GET(self):
        hits.append(self.path)
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b"echo downloaded\n")


srv = ThreadingHTTPServer(("127.0.0.1", 0), Sink)
threading.Thread(target=srv.serve_forever, daemon=True).start()
url0 = "http://127.0.0.1:" + str(srv.server_port)


@attempt
def notify():
    settings = dict(
        type="webhook",
        webhookMethod="POST",
        webhookUrl=url0 + "/hook",
        webhookContentType="application/json",
        webhookBody="title:$title\nmessage:$content",
    )
    U("user/notification", settings)
    G("user/notification")
    U("system/notify", dict(title="acceptance", content="notice123"))
    G("system/notify-log")
    until(lambda: "delivered" in hits, 15)


@attempt
def subscriptions():
    p = "subscriptions"
    sub = dict(
        alias="acceptance",
        type="file",
        url=url0 + "/owner/payload.sh",
        schedule_type="crontab",
        schedule="0 0 1 1 *",
        autoAddCron=False,
        autoDelCron=False,
        sub_before="echo test",
        sub_after="echo done",
    )
    i = idx(P(p, sub))
    G(p)
    path = p + "/" + str(i)
    U(p + "/disable", [i])
    U(p, dict(**sub, id=i, name="download"))
    U(p + "/enable", [i])
    assert G(path)["name"] == "download"
    U(p + "/run", [i])
    time.sleep(2)
    U(p + "/stop", [i])
    U(p + "/status", dict(ids=[i], status="1"))
    G(path + "/log")
    G(path + "/logs")
    D(p, [i])
    assert "/owner/payload.sh" in hits


@attempt
def auth():
    global token
    G("user/login-log")
    b = dict(ip="192.0.2.16")
    U("user/ip-blacklist", b)
    G("user/ip-blacklist")
    D("user/ip-blacklist", b)
    av = base64.b64decode(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII="
    )
    U("user/avatar", upload=("avatar", "face.png", "image/png", av))
    a = "user/two-factor/"
    secret = G(a + "init")["secret"]

    def otp():
        key = base64.b32decode(secret + "=" * ((-len(secret)) % 8))
        digest = hmac.new(key, struct.pack(">Q", int(time.time() // 30)), hashlib.sha1).digest()
        pos = digest[-1] & 15
        return "%06d" % ((int.from_bytes(digest[pos : pos + 4], "big") & 0x7FFFFFFF) % 1000000)

    assert U(a + "active", dict(code=otp()))
    token = ""
    P("user/login", cred, expected=420)
    time.sleep(31 - time.time() % 30)
    token = U(a + "login", dict(**cred, code=otp()))["token"]
    U(a + "deactivate")
    token = ""
    token = P("user/login", cred)["token"]
    U("system/auth/reset", dict(retries=0))
    token = ""
    token = P("user/login", cred)["token"]
    U("user", dict(**cred))
    token = ""
    token = P("user/login", cred)["token"]
    P("user/logout")
    token = ""
    token = P("user/login", cred)["token"]
    assert G("user")["username"] == "isolated"


@attempt
def backup():
    U("system/config/panel-title", dict(panelTitle="before-import"))
    fixture = root / "scripts" / "backup-link-test"
    fixture.mkdir()
    (fixture / "target").write_text("preserved")
    (fixture / "link").symlink_to("target")
    data = U("system/data/export", dict(type=["base", "scripts"]), raw=True)
    (fixture / "link").unlink()
    (fixture / "target").write_text("overwritten")
    assert data[:2] == b"\x1f\x8b"
    U("system/config/panel-title", dict(panelTitle="replaced"))
    assert G("system/config")["info"]["panelTitle"] == "replaced"
    U("system/data/import", upload=("data", "data.tgz", "application/gzip", data))


@attempt
def restart():
    global token, db
    for route in ["update/data", "update/reload", "system/reload"]:
        before = G("health")["build"]["instanceId"]
        db.close()
        U(route, {})
        time.sleep(1.6)
        for _ in range(55):
            try:
                c = http.client.HTTPConnection("127.0.0.1", 5700, timeout=2)
                c.request("GET", "/api/health")
                item = json.loads(c.getresponse().read())["data"]
                if item["build"]["instanceId"] != before and item["status"] == "ok":
                    break
            except Exception:
                pass
            time.sleep(0.25)
        else:
            raise TimeoutError()
        db = sqlite3.connect(
            "file:/ql/data/db/database.sqlite?mode=ro", uri=True, isolation_level=None, timeout=3
        )
        restored = root / "scripts" / "backup-link-test" / "link"
        assert restored.is_symlink() and restored.read_text() == "preserved"
        assert G("system/config")["info"]["panelTitle"] == "before-import"
        assert G("user")["username"] == "isolated"


seen = {c["key"] for c in calls if c["passed"]}
integrity = db.execute("PRAGMA quick_check").fetchone()[0]
missing = sorted(expected_routes - seen)
extra = sorted(seen - expected_routes)
print(
    json.dumps(
        dict(
            ok=not bad
            and not missing
            and not extra
            and all(i["passed"] for i in calls)
            and integrity == "ok",
            calls=calls,
            steps=steps,
            failed=bad,
            integrity=integrity,
            missing=missing,
            extra=extra,
        )
    )
)
