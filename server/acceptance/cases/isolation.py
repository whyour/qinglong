# Executed after common.py by standalone.py in a fresh test container.


def get(i, tag=None):
    conn = http.client.HTTPConnection("127.0.0.1", 5700, timeout=12)
    h = {"Authorization": "Bearer " + token, "X-Platform": "desktop"}
    if tag:
        h["If-None-Match"] = tag
    conn.request("GET", "/api/crons?page=1&size=10&searchValue=unique-" + str(i), headers=h)
    r = conn.getresponse()
    data = r.read()
    conn.close()
    return r.status, r.getheader("ETag"), data


for i in range(2):
    call("crons", dict(name="unique-" + str(i), command="true", schedule="5 1 1 1 *"), "POST")
tags = [get(i)[1] for i in range(2)]
res.update(hasETag=all(tags), different=tags[0] != tags[1])
with ThreadPoolExecutor(64) as p:
    db.execute("begin exclusive")
    try:
        work = [p.submit(get, i % 2, tags[i % 2] if i % 4 >= 2 else None) for i in range(64)]
        time.sleep(0.65)
    finally:
        db.rollback()
    reads = [f.result() for f in work]
    res["conditional"] = Counter(v[0] for v in reads)
    for i, (status, tag, data) in enumerate(reads):
        if tags[i % 2] and i % 4 >= 2:
            assert status == 304 and not data
        else:
            assert status == 200 and [row["name"] for row in json.loads(data)["data"]["data"]] == [
                "unique-" + str(i % 2)
            ]
    db.execute("begin exclusive")
    try:
        work = [p.submit(get, i % 2) for i in range(64)]
        time.sleep(0.75)
        res["blocked"] = sum(not x.done() for x in work)
        with sqlite3.connect(root / "db/keyv.sqlite", timeout=3) as authdb:
            row = json.loads(
                authdb.execute("select value from keyv where key='keyv:authInfo'").fetchone()[0]
            )
            row["value"]["tokens"] = {}
            row["value"]["token"] = ""
            authdb.execute("update keyv set value=? where key='keyv:authInfo'", (json.dumps(row),))
    finally:
        db.rollback()
    res["afterRevoke"] = Counter(x.result()[0] for x in work)
    res["denied"] = get(0)[0]
    token = ""
    token = call("user/login", auth, "POST")["token"]
    res["retry"] = get(0)[0]
    res["ok"] = (
        res["hasETag"]
        and res["different"]
        and res["blocked"] == 64
        and res["afterRevoke"] == {401: 64}
        and res["retry"] == 200
        and res["denied"] == 401
    )
print(json.dumps(res))
