# Executed after common.py by standalone.py in a fresh test container.
from math import ceil


def read_once(query):
    start = time.monotonic()
    conn = http.client.HTTPConnection("127.0.0.1", 5700, timeout=15)
    try:
        conn.request(
            "GET",
            "/api/crons?" + query,
            headers={"Authorization": "Bearer " + token, "X-Platform": "desktop"},
        )
        reply = conn.getresponse()
        raw = reply.read()
        elapsed = round((time.monotonic() - start) * 1000, 2)
        if reply.status == 200:
            assert json.loads(raw)["code"] == 200
        else:
            assert reply.status == 503 and reply.getheader("Retry-After") == "1"
        return reply.status, reply.getheader("ETag"), raw, elapsed
    finally:
        conn.close()


def run(queries, hold, compare=False):
    # Sequential references are collected before taking the lock. No retries.
    expected = {q: read_once(q)[:3] for q in set(queries)} if compare else {}
    n = len(queries)
    barrier = threading.Barrier(n + 1)

    def client(q):
        barrier.wait(timeout=15)
        return read_once(q)

    with ThreadPoolExecutor(max_workers=n) as pool:
        jobs = [pool.submit(client, q) for q in queries]
        db.execute("BEGIN EXCLUSIVE")
        try:
            barrier.wait(timeout=15)
            start = time.monotonic()
            time.sleep(hold)
        finally:
            db.rollback()
        lock_ms = round((time.monotonic() - start) * 1000, 2)
        rows = [j.result() for j in jobs]
    return dict(
        n=n,
        keys=len(set(queries)),
        hold=hold,
        lockMs=lock_ms,
        first=Counter(row[0] for row in rows),
        p99Ms=sorted(row[-1] for row in rows)[ceil(0.99 * n) - 1],
        checked=n if compare else 0,
        mismatches=sum(
            row[:3] != expected[q] for q, row in zip(queries, rows) if compare
        ),
    )


first = "page=1&size=10"
pages = ["page=%d&size=10" % i for i in range(1, 121)]
searches = [first + "&searchValue=name:batch%03d" % i for i in range(120)]
res["cases"] = [
    run([first] * 300, 0.7),
    run(pages, 1.25),
    run([first] * 16, 9.2),
    run([first] * 32, 0),
]
for i in range(37):
    call("crons", dict(name="batch%03d" % i, command="true", schedule="5 1 1 1 *"), "POST")
mixed = [
    "page=%d&size=%d&searchValue=%s" % (page, size, term)
    for page in range(1, 21)
    for size in (2, 10)
    for term in ("batch", "batch01", "absent")
]
for qs in (pages, searches, mixed):
    res["cases"].append(run(qs, 1.25, compare=True))
for size in (51, 100, 200, 500):
    large = [f"page={i}&size={size}" for i in range(1, 121)]
    res["cases"].append(dict(run(large, 1.25, compare=True), size=size))
res["integrity"] = db.execute("pragma quick_check").fetchone()[0]
res["ok"] = res["integrity"] == "ok" and all(
    r["first"] == {503 if i == 2 else 200: r["n"]} and r["mismatches"] == 0
    for i, r in enumerate(res["cases"])
)
print(json.dumps(res))
