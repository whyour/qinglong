import datetime
import json
import sqlite3
import time

# This fixture IP is reserved for documentation and differs from the login connection.
with sqlite3.connect('/ql/data/db/database.sqlite') as db:
    now = datetime.datetime.now(datetime.timezone.utc).isoformat()
    entry = {
        "timestamp": int(time.time() * 1000),
        "address": "E2E-TEST-NET",
        "ip": "192.0.2.24",
        "platform": "desktop",
        "status": 1,
    }
    db.execute(
        "INSERT INTO Auths (type,info,createdAt,updatedAt) VALUES (?,?,?,?)",
        ("loginLog", json.dumps(entry), now, now),
    )
