"""Use only synthetic release trees. Never launch a service."""
import hashlib
import json
import os
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch

module = runpy.run_path(str(Path(__file__).resolve().parents[2] / "scripts/npm-panel/switch.py"))
precedence = module["precedence"]
activate = module["check_activation"]


class Versions(unittest.TestCase):
    def test_major_transition(self):
        stable = {"qinglong": {"version": "3.0.0", "sha256": "a" * 64}}
        activate({"version": "2.25.0"}, stable)
        for older in ("2.25.0", "3.0.0-rc.10"):
            candidate = {"qinglong": {"version": older, "sha256": "b" * 64}}
            activate(candidate, stable)
            with self.assertRaisesRegex(ValueError, "downgrade"):
                activate(stable, candidate)

    def test_online_update_is_the_activation_baseline(self):
        original = {"qinglong": {"version": "3.0.0", "sha256": "a" * 64}}
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            slots = root / "runtime/.rust-releases"
            pointer = slots / "active.json"
            release = module["active_release"]
            self.assertIsNone(release(root, original))
            slot = slots / "00000000-0000-0000-0000-000000000001"
            binary = slot / "static/build/qinglong-runtime-shadow"
            binary.parent.mkdir(parents=True)
            binary.write_bytes(b"backend")
            (slot / "package.json").write_text('{"version":"3.1.0"}')
            job = dict(id=slot.name, status="completed", rust=True, version="3.1.0",
                       backendSha256=hashlib.sha256(b"backend").hexdigest())
            pointer.write_text(json.dumps(job))
            active = release(root, original)
            for version, message in [("3.0.1", "downgrade"), ("3.1.0", "order")]:
                with self.assertRaisesRegex(ValueError, message):
                    activate(original, {"qinglong": {"version": version}}, active)
            activate(original, {"qinglong": {"version": "3.1.1"}}, active)
            binary.write_bytes(b"changed")
            with self.assertRaisesRegex(ValueError, "record"):
                release(root, original)
            pointer.write_text(json.dumps(dict(job, id="../outside")))
            with self.assertRaisesRegex(ValueError, "invalid"):
                release(root, original)

    def test_order(self):
        order = ["1.0.0-alpha", "1.0.0-alpha.1", "1.0.0-alpha.beta", "1.0.0-beta",
                 "1.0.0-beta.2", "1.0.0-beta.11", "1.0.0-rc.1", "1.0.0", "1.0.1-dev"]
        for old, new in zip(order, order[1:]):
            self.assertLess(precedence(old), precedence(new))
        self.assertEqual(precedence("2.25.0+build.3"), precedence("2.25.0"))
        for bad in ["2.25", "02.25.0", "2.25.0-rc.03", "2.25.0-rc..3", None]:
            with self.assertRaises(ValueError):
                precedence(bad)

    def test_native_identity_and_legacy_migration(self):
        new = {"qinglong": {"version": "2.25.0", "sha256": "b" * 64}}
        activate({"version": "2.25.0"}, new)
        activate(new, new)
        with self.assertRaisesRegex(ValueError, "order"):
            activate({"qinglong": dict(new["qinglong"], sha256="a" * 64)}, new)
        with self.assertRaisesRegex(ValueError, "downgrade"):
            activate(new, {"qinglong": {"version": "2.25.0-rc.11"}})

    def test_refusal_precedes_side_effects(self):
        with tempfile.TemporaryDirectory() as base:
            root = Path(base).resolve()
            old, new, data = root / "old", root / "new", root / "data"
            current = root / "current"
            (old / "static/build").mkdir(parents=True)
            (old / "static/build/app.js").touch()
            new.mkdir()
            (data / "db").mkdir(parents=True)
            database = data / "db/database.sqlite"
            database.write_bytes(b"untouched")
            current.symlink_to(old)
            (old / ".env").write_text("fixture")
            meta = dict(name="@whyour/qinglong", version="2.25.0-rc.10")
            (old / "package.json").write_text(json.dumps(meta))
            (new / "package.json").write_text(json.dumps(dict(
                meta, qinglong={"version": "2.25.0-rc.2"})))
            switch = module["switch_release"]
            with patch.dict(switch.__globals__, ROOT=new), patch.dict(
                    os.environ, QL_DATA_DIR=str(data), QL_SCHEDULER="node"):
                with self.assertRaisesRegex(ValueError, "downgrade"):
                    switch("activate", current)
            self.assertEqual(current.resolve(), old)
            self.assertEqual(database.read_bytes(), b"untouched")
            self.assertFalse((new / ".env").exists())
            self.assertFalse((new / ".previous.json").exists())


if __name__ == "__main__":
    unittest.main()
