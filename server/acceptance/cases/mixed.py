# Executed after common.py by standalone.py in a fresh test container.

import statistics

res["windows"] = []


def read(n):
    page = 1 + n % 4
    t = time.monotonic()
    c, obj = call(f"crons?page={page}&size=5", check=False)
    assert c == "200/200" and isinstance(obj["data"]["data"], list)
    if page == 1:
        assert len(obj["data"]["data"]) == 5
    else:
        assert not obj["data"]["data"]
    return round((time.monotonic() - t) * 1000)


def change(j):
    desired = "round-" + str(j)
    t = time.monotonic()
    call("envs", dict(id=eid, name="SYNTHETIC", value=desired), "PUT")
    assert call("envs/" + str(eid))["value"] == desired
    return round((time.monotonic() - t) * 1000)


def monitoring():
    d = call("health")
    return d.get("status") == "ok" and all(d.get("services", {}).values())


for i in range(5):
    call("crons", dict(name=f"probe-{i}", command="true", schedule="0 0 1 1 *"), "POST")
eid = call("envs", [dict(name="SYNTHETIC", value="initial")], "POST")[0]["id"]
delays = []
writes = []
t0 = time.monotonic()
try:
    with ThreadPoolExecutor(92) as pool:
        for i in range(125):
            started = time.monotonic()
            hold = (0.12, 0.65, 1.15, 0, 0.35)[i % 5]
            if hold:
                db.execute("begin exclusive")
            try:
                readers = [pool.submit(read, j) for j in range(88)]
                w = pool.submit(change, i)
                if hold:
                    time.sleep(hold)
            finally:
                db.rollback()
            lat = [v.result() for v in readers]
            writes.append(w.result())
            delays += lat
            assert monitoring()
            assert read(0) < 2500
            if i % 5 == 4:
                stat = Path("/proc/1/status").read_text().splitlines()
                res["windows"].append(
                    dict(
                        windows=i + 1,
                        maxMs=max(delays[-440:]),
                        writesMs=max(writes[-5:]),
                        rssKiB=int(next(v for v in stat if v.startswith("VmRSS:")).split()[1]),
                        threads=int(next(v for v in stat if v.startswith("Threads:")).split()[1]),
                    )
                )
            time.sleep(max(0, 1.12 - (time.monotonic() - started)))
    res.update(
        reads=len(delays),
        writes=len(writes),
        seconds=round(time.monotonic() - t0, 2),
        readP99Ms=sorted(delays)[int(0.99 * len(delays))],
        maxReadMs=max(delays),
        maxWriteMs=max(writes),
        integrity=db.execute("pragma integrity_check").fetchone()[0],
        foreignKeyErrors=len(db.execute("pragma foreign_key_check").fetchall()),
    )
    res["ok"] = res["integrity"] == "ok" and not res["foreignKeyErrors"]
except Exception as exc:
    import traceback

    res.update(
        ok=False,
        exception=[
            type(exc).__name__,
            str(exc)[:70],
            traceback.extract_tb(exc.__traceback__)[-1].lineno,
        ],
    )
print(json.dumps(res))
