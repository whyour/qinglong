"""Run the compiled npm CLI against a disposable, loopback-only Rust panel."""
import os
from pathlib import Path
import secrets
import subprocess

from panel import fixture, panel


def run_cli():
    script = Path(__file__).resolve().parents[2] / 'cli/test/linux/openapi.cjs'
    with fixture() as root, panel(root, secrets.token_hex(32)) as port:
        env = dict(PATH=os.environ['PATH'], HOME=str(root), TMPDIR=str(root),
                   QL_PANEL_INTEGRATION='1', QL_RUST_FIXTURE_PORT=str(port))
        subprocess.run(['node', script], env=env, cwd=root, check=True, timeout=180)


if __name__ == '__main__':
    run_cli()
