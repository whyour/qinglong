"""Local-only fixture for a disposable QingLong container launched by run.mjs."""
import base64
import csv
import hashlib
import io
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import zipfile

if os.environ.get("QL_UI_FIXTURE_CONTAINER") != "1":
    raise RuntimeError("Start the fixture only in the disposable panel container")

ROOT = Path("/tmp/ql-ui-offline-wheelhouse")
ROOT.mkdir(exist_ok=True)
for role in ["desktop", "mobile"]:
    module = "ui_gate_fixture_" + role
    info = module + "-1.0.dist-info/"
    files = {
        module + "/__init__.py": b"VALUE = 'UI_FIXTURE_INSTALLED'\n",
        info + "METADATA": ("Metadata-Version: 2.1\nName: " + module.replace("_", "-") + "\nVersion: 1.0\n\n").encode(),
        info + "WHEEL": b"Wheel-Version: 1.0\nGenerator: ui-gate\nRoot-Is-Purelib: true\nTag: py3-none-any\n"
    }
    record = io.StringIO()
    writer = csv.writer(record, lineterminator="\n")
    for filename, content in files.items():
        digest = base64.urlsafe_b64encode(hashlib.sha256(content).digest()).rstrip(b"=").decode()
        writer.writerow([filename, "sha256=" + digest, len(content)])
    writer.writerow([info + "RECORD", "", ""])
    files[info + "RECORD"] = record.getvalue().encode()
    with zipfile.ZipFile(ROOT / (module + "-1.0-py3-none-any.whl"), "w") as whl:
        for name, content in files.items():
            whl.writestr(name, content)

class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if not self.path.startswith("/gate/ui_gate_") or not self.path.endswith(".sh"):
            self.send_error(404)
            return
        content = b"#!/bin/sh\n# UI_SUBSCRIPTION_FILE_OK\necho UI_SUBSCRIPTION_FILE_OK\n"
        self.send_response(200)
        self.send_header("Content-Type", "text/plain")
        self.send_header("Content-Length", str(len(content)))
        self.end_headers()
        self.wfile.write(content)

ThreadingHTTPServer(("127.0.0.1", 18083), Handler).serve_forever()
