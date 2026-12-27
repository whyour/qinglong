"""Executed after common.py inside a fresh, network-isolated test container."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

assert mode in ("seed", "adopt", "quarantine", "resume", "legacy", "return")
manifest = root / "subscription-test.json"
gate = root / "proceed"
events = root / "events"
downloaded = []


class Scripts(BaseHTTPRequestHandler):
    def do_GET(self):
        downloaded.append(self.path)
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b"echo isolated\n")

    def log_message(self, *args):
        pass


source = ThreadingHTTPServer(("127.0.0.1", 18878), Scripts)
threading.Thread(target=source.serve_forever, daemon=True).start()


def wait(predicate):
    for _ in range(600):
        if predicate():
            return
        time.sleep(0.05)
    raise TimeoutError("subscription transition")


def create(alias, interval=86400):
    doc = dict(name=alias, alias=alias, type="file", autoAddCron=False, autoDelCron=False,
               url=f"http://127.0.0.1:18878/files/{alias}.sh", schedule_type="interval",
               interval_schedule=dict(type="seconds", value=interval),
               sub_before=f"echo begin-{alias} >> /ql/data/events; "
                          "while [ ! -e /ql/data/proceed ]; do sleep .05; done",
               sub_after=f"echo end-{alias} >> /ql/data/events")
    data = call("subscriptions", doc, "POST")
    return (data[0] if isinstance(data, list) else data)["id"]


def counts():
    return Counter(events.read_text().splitlines()) if events.exists() else Counter()


def verify(stage):
    assert db.execute("pragma integrity_check").fetchone() == ("ok",)
    assert not db.execute("pragma foreign_key_check").fetchall()
    print(json.dumps(dict(stage=stage, markers=counts(), pulls=len(downloaded))))


def state(sid):
    return call(f"subscriptions/{sid}")


def pending(sid):
    return db.execute("SELECT pending_due FROM RustSubscriptionQueue WHERE id=? AND started=1",
                      (sid,)).fetchone() not in (None, (None,))


def resolve(sid, key, keep=False, expected="200/200"):
    body = dict(id=sid, token=key, reviewed=True, runPending=keep)
    pair, _ = call("subscriptions/reconcile", body, "PUT", False)
    assert pair == expected, (sid, pair, expected)


if mode == "seed":
    n = max(4, os.cpu_count())
    assert n <= 16
    ids = {str(create("pull" + str(i))): "pull" + str(i) for i in range(n + 2)}
    call("subscriptions/run", list(map(int, ids)), "PUT")
    wait(lambda: sum(counts().values()) == n)
    active = [str(r["id"]) for r in call("subscriptions") if r["status"] == 0]
    queued = [str(r["id"]) for r in call("subscriptions") if r["status"] == 3]
    assert len(active) == n and len(queued) == 2
    manifest.write_text(json.dumps(dict(ids=ids, active=active, queued=queued)))
else:
    data = json.loads(manifest.read_text())
    ids, active, queued = data["ids"], data["active"], data["queued"]
    sid = data.get("slow")

if mode == "adopt":
    gate.touch()
    wait(lambda: all(state(int(i))["status"] == 1 for i in queued))
    for i in ids:
        assert counts()["begin-" + ids[i]] == 1
        assert counts()["end-" + ids[i]] == int(i in queued)
    assert len(downloaded) == len(queued)
    for i in active:
        key = state(int(i))["recovery"]["token"]
        resolve(int(i), key)
        resolve(int(i), key, expected="409/409")
    gate.unlink()
    sid = create("slow", 3)
    data["slow"] = sid
    manifest.write_text(json.dumps(data))
    call("subscriptions/run", [sid], "PUT")
    wait(lambda: pending(sid))
    assert counts()["begin-slow"] == 1

if mode == "quarantine":
    assert db.execute("SELECT count(*) FROM sqlite_master WHERE name='test_power_loss'").fetchone() == (0,)
    review = state(sid)["recovery"]
    assert review["pendingDue"] > 0
    assert next(s for s in call("subscriptions") if s["id"] == sid)["recovery"] == review
    for action in ("stop", "run", "disable", "enable"):
        assert call("subscriptions/" + action, [sid], "PUT", False)[0] == "409/409"
    resolve(sid, "!" * 32, True, "409/409")
    gate.touch()
    time.sleep(6.5)
    assert counts()["begin-slow"] == 1 and not downloaded
    assert not db.execute("SELECT 1 FROM RustSubscriptionClock WHERE id=?", (sid,)).fetchall()

if mode == "resume":
    key = state(sid)["recovery"]["token"]
    resolve(sid, key, True)
    resolve(sid, key, True, "409/409")
    wait(lambda: counts()["end-slow"] >= 1)
    assert counts()["begin-slow"] == 2
    wait(lambda: counts()["end-slow"] >= 4)
    wait(lambda: state(sid)["status"] == 1)
    call("subscriptions/disable", [sid], "PUT")
    assert counts()["begin-slow"] == 5 and len(downloaded) == 4
    assert not db.execute("SELECT 1 FROM RustSubscriptionQueue").fetchall()

if mode in ("legacy", "return"):
    assert state(sid)["status"] == 1 and state(sid)["is_disabled"] == 1
    before = counts()["end-slow"]
    assert before == (4 if mode == "legacy" else 7)
    call("subscriptions/enable", [sid], "PUT")
    wait(lambda: counts()["end-slow"] >= before + 3)
    wait(lambda: state(sid)["status"] == 1)
    call("subscriptions/disable", [sid], "PUT")
    assert counts()["begin-slow"] == before + 4 and len(downloaded) == 3
    for i in ids:
        assert counts()["begin-" + ids[i]] == 1
        assert counts()["end-" + ids[i]] == int(i in queued)

verify(mode)
source.shutdown()
