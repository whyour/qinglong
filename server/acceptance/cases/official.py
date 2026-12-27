# Executed after common.py by standalone.py in a fresh test container.

import subprocess, re


def probe():
    return json.loads(
        subprocess.check_output(["/ql/bin/qinglong-runtime-shadow", "--upgrade-probe"])
    )


res = dict(ok=False, branch=os.getenv("QL_BRANCH"), before=probe(), timeline=[])
try:
    st, obj = call("system/update-check", {}, "PUT", False)
    res["check"] = [st, list((obj.get("data") or {}).keys())]
    binding = {"upgradeTarget":obj["data"]["upgradeTarget"]}
    job = call("system/update", binding, "PUT")
    res["submitted"] = job["status"]
    res["joined"] = call("system/update", binding, "PUT")["id"] == job["id"]

    def watch(job):
        for i in range(1440):
            time.sleep(0.5)
            row = call("system/update-status")
            if row.get("id") != job["id"]:
                continue
            if (
                not res["timeline"]
                or any(row.get(k) != res["timeline"][-1].get(k) for k in ("phase", "status"))
                or not i % 60
            ):
                item = {
                    k: row[k]
                    for k in [
                        "phase",
                        "status",
                        "error",
                        "sourceCommit",
                        "totalBytes",
                        "downloadedBytes",
                        "version",
                        "stageDirectory",
                    ]
                    if k in row
                }
                if item.get("error"):
                    item["error"] = re.sub(r"https?://\S+", "<url>", str(item["error"]))[:450]
                res["timeline"].append(item)
            if row.get("status") in ["ready", "failed", "success", "completed"]:
                return row
        raise TimeoutError()

    row = watch(job)
    if row.get("status") == "ready":
        result = watch(call("system/reload", dict(type="system",downloadId=row["id"]), "PUT"))
        res["ok"] = (
            result["status"] in ("success", "completed") and call("health")["status"] == "ok"
        )
    res["after"] = probe()
    res["health"] = call("health")["status"]
except Exception as e:
    res["exception"] = type(e).__name__ + str(e)[:110]
print(json.dumps(res))
