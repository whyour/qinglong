"""Offline, side-by-side npm switch. Never uninstall a release or restore an old DB."""
import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import sqlite3
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parent


def precedence(value):
    # Compare the upstream release, never the generated platform / SHA suffix.
    if not isinstance(value, str) or len(value) > 256:
        raise ValueError("invalid panel version")
    match = re.fullmatch(
        r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
        r"(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?"
        r"(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?", value)
    if not match:
        raise ValueError("invalid panel version")
    major, minor, patch, pre = match.groups()
    parts = []
    for component in pre.split(".") if pre else ():
        if component.isdigit():
            if len(component) > 1 and component.startswith("0"):
                raise ValueError("invalid numeric prerelease")
            parts.append((0, int(component)))
        else:
            parts.append((1, component))
    return int(major), int(minor), int(patch), pre is None, tuple(parts)


def check_activation(src, dest, active=None):
    installed = src.get("qinglong")
    candidate = dest["qinglong"]
    before = precedence(installed["version"] if installed else src["version"])
    if active:
        # Online updates leave the enclosing npm package unchanged. An active
        # slot has no npm archive hash to establish same-release equivalence.
        before = max(before, precedence(active["version"]))
    after = precedence(candidate["version"])
    if after < before:
        raise ValueError("use a matching rollback receipt for downgrades")
    # No monotonic build number is present in this archive format. Keep the
    # same-release Node migration, but don't guess ordering from Git hashes.
    if installed and before == after:
        if active or not installed.get("sha256") or installed["sha256"] != candidate["sha256"]:
            raise ValueError("different native builds have no proven upgrade order")


def file_digest(path):
    if path.resolve(strict=True) != path or not path.is_file():
        raise ValueError("expected regular installation files")
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def installation_identity(root, package):
    native = package.get("qinglong")
    entry = root / ("runtime/static/build/qinglong-runtime-shadow" if native else "static/build/app.js")
    backend = file_digest(entry)
    if native and backend != native["backendSha256"]:
        raise ValueError("missing or damaged native installation")
    return {"manifest": file_digest(root / "package.json"), "backend": backend}


def active_release(root, package):
    if not package.get("qinglong"):
        return None
    slots = root / "runtime/.rust-releases"
    pointer = slots / "active.json"
    if pointer.is_symlink() or slots.is_symlink():
        raise ValueError("invalid active release path")
    if not pointer.exists():
        return None
    if pointer.resolve(strict=True) != pointer or not pointer.is_file():
        raise ValueError("invalid active release pointer")
    job = json.loads(pointer.read_text())
    if (not isinstance(job, dict) or job.get("status") != "completed" or job.get("rust") is not True
            or not isinstance(job.get("id"), str) or not re.fullmatch(r"[0-9a-fA-F-]{36}", job["id"])):
        raise ValueError("invalid active release")
    slot = slots / job["id"]
    backend = file_digest(slot / "static/build/qinglong-runtime-shadow")
    manifest = slot / "package.json"
    identity = file_digest(manifest)
    version = json.loads(manifest.read_text())["version"]
    precedence(version)
    if version != job["version"] or backend != job["backendSha256"]:
        raise ValueError("active release does not match its record")
    return {"id": job["id"], "version": version, "backend": backend, "manifest": identity}


def switch_release(action, current):
    if not current.is_absolute() or not current.is_symlink():
        raise ValueError("current must be an absolute symlink to the installed package")
    data = Path(os.environ["QL_DATA_DIR"])
    if not data.is_absolute() or data.name != "data" or data.resolve() != data or "node_modules" in data.parts:
        raise ValueError("expected a canonical external /data path")
    database = data / "db/database.sqlite"
    if database.is_symlink() or not database.is_file() or (data / ".rust-restore-pending").exists():
        raise ValueError("missing database or restore in progress")
    if os.environ.get("QL_SCHEDULER", "node") != "node":
        raise ValueError("external crontabs need a separate handoff")
    if current.parent.resolve() != current.parent or data in current.parents or ROOT in current.parents:
        raise ValueError("store the release pointer outside data and installation trees")

    # Serialize operators. Services and automatic restarts must be stopped first.
    with (current.parent / ".npm-switch.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        old = current.resolve(strict=True)
        receipt = ROOT / ".previous.json"
        if receipt.is_symlink():
            raise ValueError("expected a regular rollback receipt")
        if action == "rollback":
            if old != ROOT:
                raise ValueError("not the active npm candidate")
            record = json.loads(receipt.read_text())
            if record["data"] != str(data) or record["pointer"] != str(current):
                raise ValueError("different installation or data directory")
            target = Path(record["release"]).resolve(strict=True)
        else:
            target = ROOT
            if old == target:
                raise ValueError("already active")

        src = json.loads((old / "package.json").read_text())
        dest = json.loads((target / "package.json").read_text())
        if src["name"] != "@whyour/qinglong" or dest["name"] != src["name"]:
            raise ValueError("unexpected package")
        if not src.get("qinglong") and not (old / "static/build/app.js").is_file():
            raise ValueError("not an installed Node panel")
        previous_slot = active_release(old, src) if action == "activate" else active_release(target, dest)
        if action == "activate":
            if active_release(target, dest):
                raise ValueError("use a fresh npm prefix without an online update")
            check_activation(src, dest, previous_slot)
        before = installation_identity(old, src)
        after = installation_identity(target, dest)
        if action == "activate":
            record = dict(pointer=str(current), data=str(data), release=str(old), version=src["version"],
                          previousIdentity=before, activeIdentity=after, previousSlot=previous_slot)
            if receipt.exists() and json.loads(receipt.read_text()) != record:
                raise ValueError("use a fresh npm prefix for this installation")
        elif (dest["version"] != record["version"] or str(target) != record["release"]
              or record.get("previousSlot") != previous_slot
              or record.get("activeIdentity") != before or record.get("previousIdentity") != after):
            raise ValueError("the installation changed since activation")
        if dest.get("qinglong"):
            native = target / "runtime/static/build/qinglong-runtime-shadow"
            subprocess.run([native, "--upgrade-probe"], check=True, timeout=30, stdout=subprocess.DEVNULL)
        elif not (target / "static/build/app.js").is_file():
            raise ValueError("missing legacy backend")

        # A live Node process does not know the Rust timer lock. Catch local
        # users of this database, in addition to the stopped-service requirement.
        for item in Path("/proc").glob("[0-9]*/fd/*"):
            try:
                if item.samefile(database):
                    raise ValueError("database is in use")
            except (FileNotFoundError, PermissionError):
                continue
        if src.get("qinglong"):
            runpy.run_path(str(ROOT / "legacy-node-entry.py"))["require_drained"](npm=True)
        else:
            db = sqlite3.connect(database.as_uri() + "?mode=ro", uri=True, timeout=0)
            try:
                for table, condition in [
                    ("Crontabs", "status IN (0,3)"),
                    ("RunningInstances", "status=0"),
                    ("CronTriggers", "state IN ('running','queued')"),
                ]:
                    if db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?", (table,)).fetchone():
                        if db.execute(f"SELECT 1 FROM {table} WHERE {condition} LIMIT 1").fetchone():
                            raise ValueError("drain the old panel first")
                    elif table == "Crontabs":
                        raise ValueError("invalid legacy database")
            finally:
                db.close()

        source = old / ".env"
        destination = target / ".env"
        if source.is_symlink() or destination.is_symlink():
            raise ValueError("expected regular .env files")
        if source.exists() and not source.is_file():
            raise ValueError("invalid source .env")
        if destination.exists():
            if not destination.is_file() or not source.exists() or destination.read_bytes() != source.read_bytes():
                raise ValueError("reconcile differing .env files first")
        elif source.exists():
            if action == "rollback":
                raise ValueError("reconcile missing previous .env first")
            with destination.open("xb") as file:
                file.write(source.read_bytes())
        if action == "activate" and not receipt.exists():
            with receipt.open("x") as file:
                json.dump(record, file)
        with tempfile.TemporaryDirectory(dir=current.parent) as tmp:
            link = Path(tmp) / "next"
            link.symlink_to(target)
            if current.resolve(strict=True) != old:
                raise ValueError("current changed")
            os.replace(link, current)
        print(f"{src['version']} -> {dest['version']}")


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["activate", "rollback"])
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    try:
        switch_release(args.action, args.current)
    except (OSError, ValueError, KeyError, TypeError, sqlite3.Error, subprocess.SubprocessError) as error:
        sys.exit(f"Offline npm switch refused ({error})")
