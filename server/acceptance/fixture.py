"""Serve only synthetic files and a controllable webhook inside the test container."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit
import os
import subprocess

assert Path('/.dockerenv').exists() and os.environ['QL_ACCEPTANCE']
scripts = Path('/ql/data/scripts')
for suffix, prefix in [('js', 'const kind'), ('ts', 'const kind: string')]:
    (scripts / ('sample.' + suffix)).write_text(
        prefix
        + ' = "'
        + suffix
        + '"; console.log("SCRIPT_OK_" + kind + "_" + process.env.UI_SAMPLE);\n'
    )
(scripts / 'restore.sh').write_text('echo ORIGINAL_CONTENT\n')
assert 'install ok installed' in subprocess.check_output(
    ['dpkg-query', '-W', '-f=${Status}', 'bash'], text=True
)


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        url = urlsplit(self.path)
        status, data = 200, b'{"ok":true}'
        if url.path.startswith('/gate/'):
            data = b'echo UI_SUBSCRIPTION_FILE_OK\n'
        elif url.path == '/hook' and 'title=' in url.query:
            if Path('/tmp/reject').exists():
                status, data = 500, b'{"error":"injected_500"}'
            with open('/tmp/hooks', 'a') as f:
                print(status, file=f)
        else:
            status = 404
        self.send_response(status)
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)


ThreadingHTTPServer(('127.0.0.1', 18083), Handler).serve_forever()
