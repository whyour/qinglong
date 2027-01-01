"""Executed on loopback by verify-deployment.py, credentials supplied via stdin."""
import http.client
import json
import sys
import time
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from threading import Thread

scenario = sys.argv[1]
port = 5700
headers = {"Content-Type": "application/json", "X-Platform": "desktop"}


def request(path, method="GET", body=None, **extra):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=8)
    try:
        conn.request(method, path, json.dumps(body) if body is not None else None, headers | extra)
        res = conn.getresponse()
        return res.status, res.read(), res.getheader("Access-Control-Allow-Origin")
    finally:
        conn.close()


def api(path, method="GET", body=None, expected=200):
    status, raw, _ = request("/api/" + path, method, body)
    data = json.loads(raw)
    assert data.get("code") == expected, (path, status, data.get("code"))
    return data.get("data")


if scenario == "proxy":
    class Proxy(BaseHTTPRequestHandler):
        def do_GET(self):
            upstream = http.client.HTTPConnection("127.0.0.1", 8101, timeout=5)
            try:
                upstream.request("GET", self.path, headers={
                    "Host": "panel.example", "X-Forwarded-Proto": "https",
                    "X-Forwarded-For": "192.0.2.5"})
                res = upstream.getresponse()
                self.send_response(res.status)
                self.end_headers()
                self.wfile.write(res.read())
            finally:
                upstream.close()

    with HTTPServer(("127.0.0.1", 0), Proxy) as proxy:
        port = proxy.server_port
        Thread(target=proxy.serve_forever, daemon=True).start()
        assert request("/panel/")[0] == 200
        assert json.loads(request("/panel/api/system")[1])["code"] == 200
        proxy.shutdown()
    port = 8101
    assert Path("/ql/data/scripts/legacy.py").read_text() == "print(42)\n"
    assert b'__ENV__DeployEnv="production"' in request("/api/env.js")[1]

if scenario == "recover":
    headers["Authorization"] = "Bearer " + previous
    assert request("/api/user")[0] == 401
    del headers["Authorization"]
if scenario in ("demo", "projected"):
    assert request("/api/system/storage-retention/preview", "POST", {})[0] == 401
    assert request("/api/system/update-check", "PUT")[0] == 401
    for folder in ("scripts", "logs"):
        assert request(f"/api/{folder}/entries/check", "POST", [["", None]])[0] == 401
token = api("user/login", "POST", account)["token"]
headers["Authorization"] = "Bearer " + token
# Query the same authenticated endpoint as Settings, including buffered events.
# Explicit dates cover a startup that changed the process time zone.
log_url = "/api/system/log?startTime=2000-01-01&endTime=2099-12-31"
status, raw, _ = request(log_url)
assert status == 200
logs = raw.decode()
zh = scenario == "demo"
assert ("青龙面板启动成功" if zh else "Qinglong ready in") in logs, scenario
assert ("HTTP 服务已监听" if zh else "HTTP listening on") in logs, scenario
assert ("数据库" if zh else "Database") in logs, scenario
if scenario in ("demo", "projected"):
    assert ("演示模式" if zh else "Demo mode") in logs
else:
    assert "Scheduler ready" in logs
assert "[ℹ️info " in logs
assert token not in logs and account["password"] not in logs
if scenario == "recover":
    assert "Account cache recovered" in logs
    api("system/log", "DELETE")
    # Use a unique command marker that must never be copied into the system log.
    marker = "private-command-marker"
    job = api("crons", "POST", {"name": marker, "command": "echo " + marker + "; exit 7",
                                "schedule": "0 0 1 1 *"})
    job_id = job["id"]
    api("crons/run", "PUT", [job_id])
    for _ in range(100):
        status, raw, _ = request(log_url)
        assert status == 200
        logs = raw.decode()
        if f"Task process failed #{job_id} (exit code 7," in logs:
            break
        time.sleep(0.1)
    assert f"Task created #{job_id}" in logs
    assert f"Task started #{job_id}" in logs
    assert f"Task process failed #{job_id} (exit code 7," in logs
    assert "[❌error " in logs and marker not in logs and token not in logs
    assert "Account cache recovered" not in logs
    api("system/log", "DELETE")
    time.sleep(0.1)
    assert b"Task started" not in request(log_url)[1]
if scenario == "normal":
    print(token)
if scenario in ("demo", "projected"):
    assert b'__ENV__DeployEnv="demo"' in request("/api/env.js")[1]
    assert isinstance(api("subscriptions?searchValue="), list)
    assert api("dependencies/refresh/active") is None
    api("dependencies/refresh/00000000-0000-0000-0000-000000000001", expected=404)
    for folder in ("scripts", "logs"):
        path = f"/api/{folder}/entries"
        status, raw, _ = request(path)
        stamps = json.loads(raw)["versions"]
        assert status == 200 and stamps
        for body, expected in ((stamps, True), ([["", "stale"]], False)):
            status, raw, _ = request(path + "/check", "POST", body)
            result = json.loads(raw)
            assert status == result["code"] == 200 and result["current"] is expected
        status, raw, _ = request(path + "/check", "POST", [])
        invalid = json.loads(raw)
        assert status == invalid["statusCode"] == 400 and "body" in invalid["validation"]
    api("scripts", "POST", {}, expected=403)
    api("logs", "DELETE", {}, expected=403)
    api("subscriptions/run", "PUT", [1], expected=403)
    api("dependencies/refresh", "POST", {"type": "nodejs"}, expected=403)
    api("envs", "POST", [{"name": "DEMO_EXAMPLE", "value": "safe"}])
    api("system/config/panel-title", "PUT", {"panelTitle": "fixture"})
    policy = {"runningInstanceRetentionDays": 7, "cronStatRetentionDays": 14}
    preview = api("system/storage-retention/preview", "POST", policy)
    assert preview["policy"] == policy and "deleted" not in preview
    api("system/storage-retention/cleanup", "POST", policy, expected=403)
    api("system/storage-retention/config", "PUT", policy, expected=403)
    api("system/config/lang", "PUT", {"lang": "en"}, expected=403)
    # Reject a non-object at the handler, without contacting the public channel.
    assert request("/api/system/update-check", "PUT", [1])[0] == 400
    api("system/update", "PUT", {}, expected=403)
    api("system/reload", "PUT", {}, expected=403)
if scenario == "demo":
    assert not Path("/tmp/unexpected").exists()
    for origin in ("https://one.example", "https://two.example"):
        allowed = request("/api/system", Origin=origin)[2]
        assert (allowed == origin) == (origin == "https://one.example") and allowed != "*"
