#!/usr/local/bin/python3 -I
"""Keep a cold Alpine handback's original root entries across Node publications."""
import fcntl
import os
from pathlib import Path
import shutil
import sqlite3
import stat
import subprocess
import sys

SPOOL = Path("/etc/crontabs")
ROOT = SPOOL / "root"
DATABASE = Path("/ql/data/db/database.sqlite")
LIST = Path("/ql/data/config/crontab.list")
LIMIT = 4 * 1024 * 1024
PULSES = b"# Qinglong Rust managed pulse spool\n"
BOUNDARY = b"# Qinglong handback external entries\n"


def read_file(path, trusted=False):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as file:
        meta = os.fstat(fd)
        if not stat.S_ISREG(meta.st_mode) or meta.st_nlink != 1 or meta.st_size > LIMIT:
            raise ValueError("invalid schedule file")
        if trusted and (meta.st_uid or meta.st_mode & 0o022):
            raise ValueError("unsafe root crontab")
        data = file.read(LIMIT + 1)
        if len(data) != meta.st_size or b"\0" in data:
            raise ValueError("invalid schedule contents")
        return data


def snapshot(db):
    row = db.execute("""
        SELECT directory, external, installed, pending
        FROM RustCronProduction WHERE id=1
    """).fetchone()
    if not row or row[0] != str(SPOOL):
        raise ValueError("expected the original Alpine system scheduler volume")
    current = read_file(ROOT, trusted=True)
    if current.decode() not in row[2:]:
        raise ValueError("unrecognized root crontab, refusing replacement")
    # Source executable bytes from the root-owned spool only. Never install
    # commands from the panel database, even when the original volume is gone.
    expected = row[1].encode()
    if expected and not expected.endswith(b"\n"):
        expected += b"\n"
    if current.count(PULSES) + current.count(BOUNDARY) != 1:
        raise ValueError("missing or ambiguous schedule boundary")
    if PULSES in current:
        external, _, _ = current.partition(PULSES)
    else:
        _, _, external = current.partition(BOUNDARY)
    if external != expected:
        raise ValueError("external schedule mismatch")
    return current, external


def publish(db):
    current, external = snapshot(db)
    managed = read_file(LIST)
    if (managed and not managed.endswith(b"\n")) or PULSES in managed or BOUNDARY in managed:
        raise ValueError("invalid managed schedule")
    combined = managed + BOUNDARY + external
    if len(combined) > LIMIT:
        raise ValueError("combined crontab too large")
    # Use the same two-image protocol as Rust. A crash on either side of
    # crontab's rename leaves an exact, recognized spool for the next boot.
    with db:
        written = db.execute("""
            UPDATE RustCronProduction SET installed=?, pending=?
            WHERE id=1 AND (installed=? OR pending=?)
        """, (current.decode(), combined.decode(), current.decode(), current.decode()))
        if written.rowcount != 1:
            raise ValueError("lost ownership of the system plan")
    if read_file(ROOT, trusted=True) != current or read_file(LIST) != managed:
        raise ValueError("concurrent schedule change")
    subprocess.run(["/bin/busybox", "crontab", "-"], input=combined, check=True)
    if read_file(ROOT, trusted=True) != combined:
        raise ValueError("crontab verification failed")
    with db:
        written = db.execute("""
            UPDATE RustCronProduction SET installed=pending, pending=NULL
            WHERE id=1 AND installed=? AND pending=?
        """, (current.decode(), combined.decode()))
        if written.rowcount != 1:
            raise ValueError("publication record changed")


def check_stock():
    # An ephemeral spool can only account for the image's own defaults.
    db = sqlite3.connect(DATABASE.as_uri() + "?mode=ro", uri=True)
    try:
        directory, external = db.execute(
            "SELECT directory, external FROM RustCronProduction WHERE id=1"
        ).fetchone()
        if directory and external:
            if directory != str(SPOOL) or external.encode() != read_file(ROOT, trusted=True):
                raise ValueError("supply the original QL_HANDOFF_CRONTABS volume")
    finally:
        db.close()


def main(args):
    if args == ["--stock"]:
        return check_stock()
    if args == ["-l"]:
        os.execv("/bin/busybox", ["busybox", "crontab", "-l"])
    if args not in (["--check"], ["--published"], [str(LIST)]):
        raise ValueError("protected handback permits only the panel plan and crontab -l")
    if (os.geteuid() or os.environ.get("QL_SCHEDULER") != "system"
            or shutil.which("crontab") != "/usr/local/bin/crontab"
            or not os.access("/bin/busybox", os.X_OK)):
        raise ValueError("expected Alpine root, system scheduling and the read-only adapter")
    if DATABASE.is_symlink() or DATABASE.resolve() != DATABASE or LIST.parent.resolve() != LIST.parent:
        raise ValueError("unexpected panel paths")
    fd = os.open(SPOOL, os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        meta = os.fstat(fd)
        if meta.st_uid or meta.st_mode & 0o022 or SPOOL.resolve() != SPOOL:
            raise ValueError("unsafe spool")
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        check = args != [str(LIST)]
        db = sqlite3.connect(DATABASE.as_uri() + ("?mode=ro" if check else "?mode=rw"), uri=True)
        try:
            if check:
                current, external = snapshot(db)
                if args == ["--published"]:
                    if current != read_file(LIST) + BOUNDARY + external or not db.execute(
                        "SELECT 1 FROM RustCronProduction WHERE id=1 AND pending IS NULL AND installed=?",
                        (current.decode(),),
                    ).fetchone():
                        raise ValueError("old panel did not confirm the protected schedule")
            else:
                publish(db)
        finally:
            db.close()
    finally:
        os.close(fd)


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except (OSError, TypeError, ValueError, sqlite3.Error, subprocess.CalledProcessError) as exc:
        sys.exit(f"Protected crontab refused ({exc})")
