"""Read-only admission check for the original Node Docker entrypoint.

Run with python3 -I and an exclusively mounted, stopped panel volume. Old
releases reset status on startup and cannot consume a durable Rust queue.
"""
import fcntl
import os
from pathlib import Path
import sqlite3
import sys


def require_drained(*, npm=False):
    root = Path(os.environ.get("QL_DATA_DIR") or "/ql/data")
    if not root.is_absolute() or (not npm and os.environ.get("QL_DIR", "/ql") != "/ql"):
        raise ValueError("expected an absolute data directory and the original /ql image")
    database = root / "db/database.sqlite"
    if database.is_symlink() or not database.is_file():
        raise ValueError("missing or unsafe panel database")
    # A lock held by a live Rust timer vetoes even an apparently idle snapshot.
    # The caller must also exclude auto-restarts and other hosts.
    fd = os.open(database.with_suffix(".rust-timer.lock"), os.O_RDONLY | os.O_NOFOLLOW)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        # Only the same gated container may subsequently boot from legacy.
        # The first start must still prove a parked Rust handback. Keep
        # this witness on the container layer, never in the shared volume.
        witness = Path("/run/ql-cold-handback")
        stat = os.fstat(fd)
        identity = f"{stat.st_dev}:{stat.st_ino}"
        # A standalone npm switch must always prove a fresh parked handback.
        same_volume = not npm and witness.is_file() and not witness.is_symlink() and witness.read_text() == identity
        db = sqlite3.connect(database.as_uri() + "?mode=ro", uri=True, timeout=0)
        try:
            ready, = db.execute("""
                SELECT EXISTS(SELECT 1 FROM RustCronTransfer WHERE id=1
                                AND (phase='parked' OR (phase='legacy' AND ?=1)))
                  AND EXISTS(SELECT 1 FROM RustCronProduction WHERE id=1 AND pending IS NULL)
                  AND EXISTS(SELECT 1 FROM RustCronSpecial WHERE kind='once-mode' AND epoch='manual')
                  AND NOT EXISTS(SELECT 1 FROM CronTriggers WHERE state IN ('running','queued')
                                 OR resume_pending=1 OR exit_pending=1)
                  AND NOT EXISTS(SELECT 1 FROM Crontabs WHERE status IN (0,3))
                  AND NOT EXISTS(SELECT 1 FROM RunningInstances WHERE status=0)
                  AND NOT EXISTS(SELECT 1 FROM CronStopRequests)
                  AND NOT EXISTS(SELECT 1 FROM CronConcurrencyLeases)
                  AND NOT EXISTS(SELECT 1 FROM CronConcurrencyWaiters)
                  AND NOT EXISTS(SELECT 1 FROM RustSubscriptionQueue)
                  AND NOT EXISTS(SELECT 1 FROM RustDependencyQueue)
            """, (int(same_volume),)).fetchone()
            if not ready:
                raise ValueError("ownership is not parked or work remains")
            if not npm and not same_volume:
                with witness.open("x") as file:
                    file.write(identity)
        finally:
            db.close()
    finally:
        os.close(fd)


if __name__ == "__main__":
    try:
        require_drained()
    except (OSError, ValueError, sqlite3.Error) as error:
        sys.exit(f"Legacy Node handoff refused ({error}). Recover and drain Rust, then stop cleanly.")
    entrypoint = "/ql/docker/docker-entrypoint.sh"
    os.execv(entrypoint, [entrypoint, *sys.argv[1:]])
