# Executed after common.py by standalone.py in a fresh test container.

from contextlib import closing
import hashlib

# common.py opens this handle for other cases. Do not impersonate a
# competing panel while the new executable claims the data volume.
db.close()

res = dict(ok=False, tests=[])


def wait(job):
    for idx in range(700):
        time.sleep(0.35)
        try:
            r = call("system/update-status")
        except (http.client.HTTPException, ConnectionError, TimeoutError):
            continue
        if r and r.get("id") == job["id"] and r["status"] in ("failed", "ready", "completed"):
            return {
                k: r[k]
                for k in (
                    "status",
                    "phase",
                    "error",
                    "backendSha256",
                    "nativeSha256",
                    "sourceCommit",
                    "downloadedBytes",
                    "totalBytes",
                )
                if r.get(k)
            }
    raise TimeoutError()


try:
    original = hashlib.sha256(Path("/ql/bin/qinglong-runtime-shadow").read_bytes()).hexdigest()
    res["procBefore"] = os.readlink("/proc/1/exe")
    res["beforeHash"] = hashlib.sha256(Path("/proc/1/exe").read_bytes()).hexdigest()
    res["original"] = original
    call("system/config/panel-title", dict(panelTitle="persistent"), "PUT")
    for route in ["system/reload", "update/system"]:
        rec = dict(route=route)
        res["tests"].append(rec)
        rec["before"] = call("health")["build"]["instanceId"]
        req = call("system/update", {}, "PUT")
        rec["sameDownload"] = req["id"] == call("system/update", {}, "PUT")["id"]
        rec["download"] = wait(req)
        assert rec["download"]["status"] == "ready"
        req = call(route, {"type": "system"} if route == "system/reload" else {}, "PUT")
        rec["apply"] = wait(req)
        assert rec["apply"]["status"] == "completed"
        time.sleep(2)
        rec["after"] = call("health")["build"]["instanceId"]
        assert rec["after"] != rec["before"]
        rec["procAfter"] = os.readlink("/proc/1/exe")
        rec["procHash"] = hashlib.sha256(Path("/proc/1/exe").read_bytes()).hexdigest()
        pointer = json.loads(Path("/ql/.rust-releases/active.json").read_text())
        rec["pointer"] = pointer["id"]
        p = Path("/ql/.rust-releases") / pointer["id"] / "static/build/qinglong-runtime-shadow"
        rec["sha256"] = hashlib.sha256(p.read_bytes()).hexdigest()
        rec["build"] = call("health")["build"]
        assert (
            original
            == rec["download"]["nativeSha256"]
            == rec["sha256"]
            == rec["apply"]["backendSha256"]
            == pointer["backendSha256"]
            == rec["build"]["backendSha256"]
        )
        assert rec["build"]["sourceCommit"] == rec["apply"]["sourceCommit"]
        assert rec["pointer"] == req["id"]
        assert call("system/config")["info"]["panelTitle"] == "persistent"
        assert call("user")["username"] == "isolated"
        rec["ok"] = True
    with closing(sqlite3.connect("file:" + str(db_path) + "?mode=ro", uri=True)) as check:
        res["integrity"] = check.execute("PRAGMA quick_check").fetchone()[0]
    res["ok"] = res["integrity"] == "ok"
except Exception as e:
    import traceback

    res["exception"] = [
        type(e).__name__,
        str(e)[:100],
        traceback.extract_tb(e.__traceback__)[-1].lineno,
    ]
print(json.dumps(res))
