"""In-container smoke test for npm panel update and release activation."""
import http.client
import json
import os
import runpy
import secrets
import time
from pathlib import Path

headers = {"X-Platform": "desktop", "Content-Type": "application/json"}
auth = {"username": "fixture", "password": secrets.token_hex(12) + "Aa2"}


def api(route, method="GET", body=None):
    conn = http.client.HTTPConnection("127.0.0.1", 5700, timeout=5)
    try:
        conn.request(method, "/api/" + route, json.dumps(body) if body is not None else None, headers)
        res = conn.getresponse()
        data = json.loads(res.read())
        assert data["code"] == 200, (route, res.status, data["code"])
        return data.get("data")
    finally:
        conn.close()


def wait_for(job, expected):
    for _ in range(160):
        time.sleep(0.5)
        try:
            row = api("system/update-status")
        except (OSError, http.client.HTTPException):
            continue
        if row["id"] == job["id"] and row["status"] in ("ready", "failed", "completed"):
            assert row["status"] == expected, row["status"]
            return
    raise TimeoutError(expected)


for _ in range(70):
    try:
        if api("health")["status"] == "ok":
            break
    except OSError:
        pass
    time.sleep(0.5)
else:
    raise TimeoutError("npm panel startup")
api("user/init", "PUT", auth)
headers["Authorization"] = "Bearer " + api("user/login", "POST", auth)["token"]
wait_for(api("system/update", "PUT", {}), "ready")
wait_for(api("system/reload", "PUT", {"type": "system"}), "completed")
root = Path.cwd()
switch = runpy.run_path(str(root / "switch.py"))
package = json.loads((root / "package.json").read_text())
active = switch["active_release"](root, package)
assert active["version"] == package["qinglong"]["version"]
assert active["backend"] == package["qinglong"]["backendSha256"]
assert api("health")["status"] == "ok"
zh = os.environ["QL_LANG"] == "zh"
ready = "青龙面板启动成功" if zh else "Qinglong ready in"
activated = "升级版本已激活" if zh else "Upgrade activated"
for _ in range(50):
    logs = Path("/tmp/runlog").read_text()
    if logs.count(ready) == 2:
        break
    time.sleep(0.1)
assert logs.count(ready) == 2 and logs.index(ready) < logs.index(activated) < logs.rindex(ready)
assert ("调度器已就绪" if zh else "Scheduler ready") in logs
assert auth["password"] not in logs and headers["Authorization"].split()[1] not in logs
print("npm panel update ready, applied and healthy", os.environ["QL_LANG"])
