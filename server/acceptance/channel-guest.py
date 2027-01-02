"""Run inside the disposable, disconnected candidate only. No URL overrides."""
from contextlib import closing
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
ranges = []
break_range = False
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
        url = urlsplit(self.path)
        version = url.path == "/version.yaml"
        path = url.path if version else self.path
        requests.append(path)
        file = routes.get(path)
        host = "qn.whyour.cn" if version else "github.com"
        if (not file or self.headers["Host"] != host
                or version and not (url.query.startswith("t=") and url.query[2:].isdigit())):
            self.send_error(404)
            return
        if self.headers.get("Range") and branch == "rust":
            lo, hi = map(int, self.headers["Range"].removeprefix("bytes=").split("-"))
            total = file.stat().st_size
            assert 0 <= lo <= hi < total
            ranges.append(lo)
            first = 0 if break_range and lo == 1048576 else lo
            self.send_response(206)
            self.send_header("Content-Range", f"bytes {first}-{hi}/{total}")
            self.send_header("Content-Length", str(hi-lo+1))
            self.end_headers()
            with file.open("rb") as f:
                f.seek(lo)
                self.wfile.write(f.read(hi-lo+1))
            return
        self.send_response(200)
        self.send_header("Content-Length", str(file.stat().st_size))
        self.end_headers()
        with file.open("rb") as f:
            shutil.copyfileobj(f, self.wfile, 128 * 1024)


def check_develop_versions():
    # A stable release may be older, newer, malformed or unavailable. None
    # of these states may alter the selected build or the confirmation.
    version = root / "version.yaml"
    routes[index_path] = root / "current.json"
    results = []
    for stable in ("2.25.0", "99.0.0", "invalid", None):
        version.write_text(f"version: {stable}\n")
        routes["/version.yaml"] = version if stable else None
        before = len(requests)
        item = api("system/update-check", "PUT", {})
        assert requests[before:] == [index_path]
        assert item["lastVersion"] == indexes["current"]["version"]
        assert item["sourceCommit"] == indexes["current"]["sourceCommit"]
        assert item["nativeAvailable"] and not item["hasNewVersion"]
        assert len(item["upgradeTarget"]) == 64
        assert not results or results[0] == item
        results.append(item)
    routes["/version.yaml"] = version
    invalid = root / "invalid-develop.json"
    for fields in (dict(channel="master"), dict(packages={}), dict(version="invalid")):
        invalid.write_text(json.dumps(dict(indexes["current"], **fields)))
        routes[index_path] = invalid
        before = len(requests)
        assert check_status(token) == (200, 400)
        assert requests[before:] == [index_path]
    routes[index_path] = root / "current.json"
    return results


def check_versions():
    # Serve both real HTTPS destinations only inside the private network namespace.
    # The fixture never changes curl flags, trust on the host, or production URLs.
    version = root / "version.yaml"
    if branch in ("develop", "rc"):
        if not forward:
            return check_develop_versions()
        # The older binary may still require matching stable metadata on
        # this first hop. Exercise the new policy after it activates.
        routes["/version.yaml"] = version
        version.write_text("version: " + indexes["current"]["version"] + "\n")
        routes[index_path] = root / "current.json"
        return [api("system/update-check", "PUT", {})]
    missing = root / "missing.json"
    missing.write_text(json.dumps(dict(indexes["current"], packages={})))
    if branch == "rust":
        assert api("system")["branch"] == branch
        results = []
        for label in ("current", "prior"):
            routes[index_path] = root / (label + ".json")
            before = len(requests)
            item = api("system/update-check", "PUT", {})
            assert requests[before:] == [index_path]
            if label == "prior" and preview_version_change:
                assert item["olderRelease"] and not item["nativeAvailable"]
                assert not item["hasNewVersion"] and "upgradeTarget" not in item
            else:
                assert item["nativeAvailable"] and item["hasNewVersion"] is (label == ("current" if forward else "prior"))
            assert item["sourceCommit"] == indexes[label]["sourceCommit"]
            assert item["lastVersion"] == indexes[label]["version"]
            results.append(item)
        invalid = root / "wrong-channel.json"
        invalid.write_text(json.dumps(dict(indexes["current"], channel="develop")))
        for path in (missing, invalid):
            routes[index_path] = path
            before = len(requests)
            assert check_status(token) == (200, 400)
            assert requests[before:] == [index_path]
        assert api("system/update-status")["status"] == "idle"
        return results
    routes["/version.yaml"] = version
    results = []
    link = "https://example.invalid/notes"
    advertised = root / "advertised.json"
    proposal = json.loads((root / "current.json").read_text())
    old = proposal["version"]
    proposal["version"] = "99.0.0"
    if branch == "master":
        entry = proposal["packages"][target]
        entry["url"] = entry["url"].replace(f"upgrade-rust-v{old}/", "upgrade-rust-v99.0.0/")
    advertised.write_text(json.dumps(proposal))
    wrong = root / "wrong-channel.json"
    wrong.write_text(json.dumps(dict(proposal, channel="rust")))
    for remote, index_file, available in [
        ("0.0.1", missing, False),
        ("99.0.0", missing, False),
        ("99.0.0", root / "current.json", False),
        ("99.0.0", wrong, False),
        ("99.0.0", None, None),
        ("99.0.0", advertised, True),
    ]:
        version.write_text(f"version: {remote}\nchangeLog: |\n  first\n  第二行\nchangeLogLink: {link}\n")
        routes[index_path] = index_file
        before = len(requests)
        data = api("system/update-check", "PUT", {})
        assert data["lastVersion"] == remote and data["lastLogLink"] == link
        assert data["lastLog"] == "first\n第二行\n"
        assert data["hasNewVersion"] is (available is True)
        assert data.get("nativeAvailable") is available
        assert requests[before:] == ["/version.yaml"] + ([] if remote == "0.0.1" else [index_path])
        results.append(data)
    # Missing notes can use the verified channel. Malformed notes cannot.
    routes.pop("/version.yaml")
    before = len(requests)
    fallback = api("system/update-check", "PUT", {})
    assert requests[before:] == ["/version.yaml", index_path]
    assert fallback["hasNewVersion"] and fallback["nativeAvailable"]
    assert fallback["lastVersion"] == proposal["version"]
    assert fallback["upgradeTarget"] == results[-1]["upgradeTarget"]
    routes["/version.yaml"] = version
    before = len(requests)
    version.write_text("version: invalid\n")
    assert check_status(token) == (200, 400)
    assert requests[before:] == ["/version.yaml"]
    assert api("system/update-status")["status"] == "idle"
    return results


def check_status(credential):
    headers = {"X-Platform": "desktop", "Content-Type": "application/json"}
    if credential:
        headers["Authorization"] = "Bearer " + credential
    client = http.client.HTTPConnection("127.0.0.1", 5700, timeout=30)
    try:
        client.request("PUT", "/api/system/update-check", "{}", headers)
        response = client.getresponse()
        return response.status, json.loads(response.read())["code"]
    finally:
        client.close()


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


def receipts():
    # The standalone entrypoint probes for other open SQLite handles before
    # taking ownership. Never leave the observer connected across an exec.
    return closing(sqlite3.connect("file:/ql/data/db/database.sqlite?mode=ro",
                                   uri=True, isolation_level=None, timeout=10))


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
        with receipts() as db:
            rows = db.execute("SELECT exit_code FROM CronTriggers WHERE cron_id=? AND finished_at IS NOT NULL",
                              (cron_id,)).fetchall()
        if len(rows) >= count:
            break
    assert rows == [(0,)] * count, rows
    # Redirection includes the runner's start/finish log lines. Count only
    # the command's complete marker line, independently of the exit receipts.
    assert marker.read_text().splitlines().count("live") == count
    return build


channel = "preview" if branch == "rust" else branch
index_path = "/whyour/qinglong/releases/download/upgrade-rust-" + channel + "/latest.json"
legacy_path = "/whyour/qinglong/releases/download/upgrade-" + branch + "/latest.json"
routes = {}
indexes = {}
for label in ("prior", "current"):
    index = json.loads((root / (label + ".json")).read_text())
    assert index["channel"] == branch
    entry = index["packages"][target]
    url = urlsplit(entry["url"])
    assert url.scheme == "https" and url.netloc == "github.com" and not url.query
    assert url.path.startswith("/whyour/qinglong/releases/download/upgrade-rust-")
    if branch == "rust":
        assert url.path.startswith("/whyour/qinglong/releases/download/upgrade-rust-preview/")
    file = root / (label + ".tar.gz")
    assert entry["size"] == file.stat().st_size and entry["sha256"] == digest(file)
    assert url.path not in routes
    routes[url.path] = file
    indexes[label] = index
assert indexes["prior"]["sourceCommit"] != indexes["current"]["sourceCommit"]
tls = ssl.create_default_context(ssl.Purpose.CLIENT_AUTH)
tls.minimum_version = ssl.TLSVersion.TLSv1_2
tls.load_cert_chain(root / "cert.pem", root / "key.pem")
server = ThreadingHTTPServer(("127.0.0.1", 443), Mirror)
server.socket = tls.wrap_socket(server.socket, server_side=True)
threading.Thread(target=server.serve_forever, daemon=True).start()
assert not api("system")["isInitialized"]
account = dict(username="release", password=secrets.token_hex(12) + "Aa1")
api("user/init", "PUT", account)
assert check_status(None) == (401, 401) and not requests
token = api("user/login", "POST", account)["token"]
# Preview starts on the candidate, even across a version bump. Exercise a
# same-build reload and an explicit downgrade refusal in that case.
forward = os.getenv("QL_FORWARD") == "1"
preview_version_change = not forward and branch == "rust" and indexes["prior"]["version"] != indexes["current"]["version"]
checks = check_versions()

def rejected(route, body):
    headers = {"Content-Type": "application/json", "X-Platform": "desktop", "Authorization": "Bearer " + token}
    client = http.client.HTTPConnection("127.0.0.1", 5700, timeout=30)
    try:
        client.request("PUT", "/api/" + route, json.dumps(body), headers)
        response = client.getresponse()
        assert json.loads(response.read())["code"] == 400
    finally:
        client.close()

# Change the pointer after the dialog opens, including same-version previews.
rejected("system/update", {})
checked = checks[0] if branch == "rust" else checks[-1]
assert len(checked["upgradeTarget"]) == 64
routes[index_path] = root / "prior.json"
before = len(requests)
failed = wait_job(api("system/update", "PUT", {"upgradeTarget": checked["upgradeTarget"]}), "failed")
assert "重新检查" in failed["error"] and requests[before:] == [index_path], failed
assert not Path("/ql/.rust-releases/active.json").exists()

title = secrets.token_hex(8)
api("system/config/panel-title", "PUT", dict(panelTitle=title))
marker = Path("/ql/data/transition.log")
cron = api("crons", "POST", dict(name="sentinel", command="echo live >> " + str(marker),
                                 schedule="0 0 29 2 *"))
cron_id = (cron[0] if isinstance(cron, list) else cron)["id"]
initial = indexes["prior" if forward else "current"]
assert api("system")["version"] == initial["version"]
history = [check_runtime(initial, 1)]
bootstrap = os.environ.get("QL_CHANNEL_BOOTSTRAP") == "1"
assert not bootstrap or branch == "rust"
# The stable channel must never advertise a prerelease. When both builds
# are RCs, only the rolling channels perform the actual binary transitions.
stable_refusal = branch == "master" and "-" in indexes["current"]["version"].split("+")[0]
if stable_refusal:
    for label, index in indexes.items():
        if "-" not in index["version"].split("+")[0]:
            continue
        routes[index_path] = root / (label + ".json")
        (root / "version.yaml").write_text("version: " + index["version"] + "\n")
        before = len(requests)
        assert check_status(token) == (200, 400)
        assert requests[before:] == ["/version.yaml"]
        assert not Path("/ql/.rust-releases/active.json").exists()
    assert api("health")["build"]["instanceId"] == history[0]["instanceId"]
    sequence = ()
else:
    sequence = ("current",) if bootstrap or forward or preview_version_change else ("prior", "current", "prior")
for count, label in enumerate(sequence, start=2):
    index = indexes[label]
    entry = index["packages"][target]
    routes[index_path] = root / (label + ".json")
    # Only an earlier experimental binary can request the pre-split URL.
    # The mirror is local to the disconnected test container.
    routes.pop(legacy_path, None)
    if label == "current" and branch != "rust":
        routes[legacy_path] = routes[index_path]
    binding = {}
    # A successful preview becomes the next baseline. Negotiate with the
    # running binary on every hop, including after a rollback to a bound build.
    if branch != "rust":
        (root / "version.yaml").write_text("version: " + index["version"] + "\n")
    checked = api("system/update-check", "PUT", {})
    if "upgradeTarget" in checked:
        binding["upgradeTarget"] = checked["upgradeTarget"]
        assert len(binding["upgradeTarget"]) == 64
    else:
        # Older, unbound clients are allowed only on the baseline hop.
        assert history[-1]["sourceCommit"] == indexes["prior"]["sourceCommit"]
    resume = branch == "rust" and count == 2
    if resume:
        break_range = True
        failed = wait_job(api("system/update", "PUT", binding), "failed")
        assert "分段" in failed["error"] and 0 in ranges, failed
        break_range = False
    start = len(requests)
    ready = wait_job(api("system/update", "PUT", binding), "ready")
    if binding:
        assert ready["upgradeTarget"] == binding["upgradeTarget"]
        rejected("update/system", {"downloadId": "a"*36})
        rejected("system/reload", {"type":"system"})
        assert api("system/update-status")["id"] == ready["id"]
    if resume:
        assert ranges.count(0) == 1 and ranges.count(1048576) == 2
    allowed = (index_path, legacy_path) if legacy_path in routes else (index_path,)
    assert requests[start] in allowed and set(requests[start+1:]) == {urlsplit(entry["url"]).path}
    assert ready["nativeSha256"] == entry["rustUpgrade"]["backendSha256"]
    assert ready["downloadedBytes"] == entry["size"]
    confirmation = {"downloadId":ready["id"]} if binding else {}
    if label == "current":
        job = api("system/reload", "PUT", dict(confirmation, type="system"))
    else:
        job = api("update/system", "PUT", confirmation)
    done = wait_job(job, "completed")
    assert done["sourceCommit"] == index["sourceCommit"]
    active = Path("/ql/.rust-releases")
    pointer = json.loads((active / "active.json").read_text())
    assert pointer["id"] == done["id"]
    assert digest(active / pointer["id"] / "static/build/qinglong-runtime-shadow") == ready["nativeSha256"]
    after = check_runtime(index, count)
    assert after["instanceId"] != history[-1]["instanceId"]
    history.append(after)
    if branch == "develop" and forward:
        checks.extend(check_develop_versions())
if not stable_refusal and (forward or preview_version_change):
    assert api("system")["version"] == indexes["current"]["version"]
    routes[index_path] = root / "prior.json"
    (root / "version.yaml").write_text("version: " + indexes["prior"]["version"] + "\n")
    if branch == "master" and "-" in indexes["prior"]["version"].split("+")[0]:
        # Master cannot advertise a prerelease, even with a valid package.
        assert check_status(token) == (200, 400)
    else:
        older = api("system/update-check", "PUT", {})
        assert older["olderRelease"] and not older["hasNewVersion"]
        assert not older["nativeAvailable"] and not older.get("upgradeTarget")
    # Even an exactly bound older index must be refused before transfer.
    identity = "\n".join((history[-1]["sourceCommit"], branch, target, digest(root / "prior.json")))
    binding = {"upgradeTarget": hashlib.sha256(identity.encode()).hexdigest()}
    start = len(requests)
    refused = wait_job(api("system/update", "PUT", binding), "failed")
    assert "低于当前版本" in refused["error"] and requests[start:] == [index_path], refused
    assert json.loads((active / "active.json").read_text()) == pointer
    assert api("health")["build"]["instanceId"] == history[-1]["instanceId"]
with receipts() as db:
    assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
    assert db.execute("PRAGMA foreign_key_check").fetchall() == []
    assert db.execute("SELECT count(*) FROM CronTriggers WHERE cron_id=?", (cron_id,)).fetchone() == (len(sequence) + 1,)
server.shutdown()
print(json.dumps(dict(target=target, branch=branch, isolated=True, history=history,
                      requests=requests, ranges=ranges, driftRejected=True, downgradeRejected=forward and not stable_refusal, prereleaseRejected=stable_refusal, updateChecks=checks, executions=len(sequence) + 1, bootstrap=bootstrap, integrity="ok")))
