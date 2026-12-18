"""Run inside the disposable, disconnected candidate only. No URL overrides."""
import hashlib
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import secrets
import shutil
import sqlite3
import ssl
import threading
import time
from urllib.parse import urlsplit

if not __debug__ or not Path("/.dockerenv").exists() or os.getenv("QL_CHANNEL_TEST") != "1":
    raise SystemExit("requires isolated container and assertions")
assert not os.getenv("QL_UPGRADE_INDEX_URL") and not os.getenv("QL_UPGRADE_FILE")
branch = os.environ["QL_BRANCH"]
target = os.environ["QL_TEST_TARGET"]
root = Path("/tmp/channel")
requests = []
token = None


def api(route, method="GET", body=None):
    headers = {"Content-Type": "application/json", "X-Platform": "desktop"}
    if token:
        headers["Authorization"] = "Bearer " + token
    client = http.client.HTTPConnection("127.0.0.1", 5700, timeout=30)
    try:
        client.request(method, "/api/" + route, json.dumps(body) if body is not None else None, headers)
        reply = client.getresponse()
        data = json.loads(reply.read())
        assert reply.status == data["code"] == 200, (route, reply.status, data.get("code"))
        return data.get("data")
    finally:
        client.close()


def digest(path):
    sha = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1024 * 1024), b""):
            sha.update(block)
    return sha.hexdigest()


class Mirror(BaseHTTPRequestHandler):
    def do_GET(self):
        requests.append(self.path)
        file = routes.get(self.path)
        if not file or self.headers["Host"] != "github.com":
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Length", str(file.stat().st_size))
        self.end_headers()
        with file.open("rb") as f:
            shutil.copyfileobj(f, self.wfile, 128 * 1024)


def wait_job(job, expected):
    deadline = time.monotonic() + 600
    while time.monotonic() < deadline:
        time.sleep(0.5)
        try:
            row = api("system/update-status")
        except (ConnectionError, TimeoutError, http.client.HTTPException):
            continue
        if row and row["id"] == job["id"] and row["status"] in ("completed", "failed", "ready"):
            assert row["status"] == expected, (row["phase"], row.get("error"))
            return row
    raise TimeoutError(job["id"])


def check_runtime(index, count):
    health = api("health")
    build = health["build"]
    assert health["status"] == "ok" and build["sourceCommit"] == index["sourceCommit"]
    assert build["backendSha256"] == index["packages"][target]["rustUpgrade"]["backendSha256"]
    assert api("user")["username"] == account["username"]
    assert api("system/config")["info"]["panelTitle"] == title
    assert any(row["id"] == cron_id for row in api("crons?page=1&size=10")["data"])
    api("crons/run", "PUT", [cron_id])
    for _ in range(240):
        time.sleep(0.25)
        rows = db.execute("SELECT exit_code FROM CronTriggers WHERE cron_id=? AND finished_at IS NOT NULL",
                          (cron_id,)).fetchall()
        if len(rows) >= count:
            break
    assert rows == [(0,)] * count, rows
    # Redirection includes the runner's start/finish log lines. Count only
    # the command's complete marker line, independently of the exit receipts.
    assert marker.read_text().splitlines().count("live") == count
    return build


index_path = "/whyour/qinglong/releases/download/upgrade-" + branch + "/latest.json"
routes = {}
indexes = {}
for label in ("prior", "current"):
    index = json.loads((root / (label + ".json")).read_text())
    assert index["channel"] == branch
    entry = index["packages"][target]
    url = urlsplit(entry["url"])
    assert url.scheme == "https" and url.netloc == "github.com" and not url.query
    file = root / (label + ".tar.gz")
    assert entry["size"] == file.stat().st_size and entry["sha256"] == digest(file)
    assert url.path not in routes
    routes[url.path] = file
    indexes[label] = index
assert indexes["prior"]["sourceCommit"] != indexes["current"]["sourceCommit"]
tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
tls.load_cert_chain(root / "cert.pem", root / "key.pem")
server = ThreadingHTTPServer(("127.0.0.1", 443), Mirror)
server.socket = tls.wrap_socket(server.socket, server_side=True)
threading.Thread(target=server.serve_forever, daemon=True).start()
assert not api("system")["isInitialized"]
account = dict(username="release", password=secrets.token_hex(12) + "Aa1")
api("user/init", "PUT", account)
token = api("user/login", "POST", account)["token"]
title = secrets.token_hex(8)
api("system/config/panel-title", "PUT", dict(panelTitle=title))
marker = Path("/ql/data/transition.log")
cron = api("crons", "POST", dict(name="sentinel", command="echo live >> " + str(marker),
                                 schedule="0 0 29 2 *"))
cron_id = (cron[0] if isinstance(cron, list) else cron)["id"]
db = sqlite3.connect("/ql/data/db/database.sqlite", isolation_level=None, timeout=10)
history = [check_runtime(indexes["current"], 1)]
for count, label in enumerate(("prior", "current", "prior"), start=2):
    index = indexes[label]
    entry = index["packages"][target]
    routes[index_path] = root / (label + ".json")
    start = len(requests)
    ready = wait_job(api("system/update", "PUT", {}), "ready")
    assert requests[start:] == [index_path, urlsplit(entry["url"]).path]
    assert ready["nativeSha256"] == entry["rustUpgrade"]["backendSha256"]
    assert ready["downloadedBytes"] == entry["size"]
    if label == "current":
        job = api("system/reload", "PUT", {"type": "system"})
    else:
        job = api("update/system", "PUT", {})
    done = wait_job(job, "completed")
    assert done["sourceCommit"] == index["sourceCommit"]
    active = Path("/ql/.rust-releases")
    pointer = json.loads((active / "active.json").read_text())
    assert pointer["id"] == done["id"]
    assert digest(active / pointer["id"] / "static/build/qinglong-runtime-shadow") == ready["nativeSha256"]
    after = check_runtime(index, count)
    assert after["instanceId"] != history[-1]["instanceId"]
    history.append(after)
assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
assert db.execute("PRAGMA foreign_key_check").fetchall() == []
assert db.execute("SELECT count(*) FROM CronTriggers WHERE cron_id=?", (cron_id,)).fetchone() == (4,)
server.shutdown()
print(json.dumps(dict(target=target, branch=branch, isolated=True, history=history,
                      requests=requests, executions=4, integrity="ok")))
