"""Container-only acceptance against live HTTP, using an empty or newly seeded volume."""
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import http.client
import json
import os
from pathlib import Path
import sqlite3
import sys
import threading
import time

root = Path("/ql/data")
mode = sys.argv[1]
assert Path("/.dockerenv").is_file() and os.environ["QL_ACCEPTANCE"].startswith("ql-small-")
auth = dict(username="isolated", password=os.environ["QL_TEST_PASS"])
token = ""
res = dict(ok=True)
db_path = root / "db/database.sqlite"
assert db_path.exists()
db = sqlite3.connect(db_path, timeout=5, isolation_level=None)


def call(route, body=None, method="GET", check=True):
    conn = http.client.HTTPConnection("127.0.0.1", 5700, timeout=65 if mode == "official" else 15)
    headers = {"Content-Type": "application/json", "X-Platform": "desktop"}
    if token:
        headers["Authorization"] = "Bearer " + token
    try:
        conn.request(method, "/api/" + route, None if body is None else json.dumps(body), headers)
        reply = conn.getresponse()
        raw = reply.read()
        try:
            obj = json.loads(raw)
        except ValueError:
            obj = {}
        pair = str(reply.status) + "/" + str(obj.get("code"))
        if not check:
            return pair, obj
        assert pair == "200/200", (route, pair)
        return obj.get("data")
    finally:
        conn.close()


assert not call("system")["isInitialized"]
call("user/init", auth, "PUT")
token = call("user/login", auth, "POST")["token"]
assert call("user")["username"] == "isolated"
