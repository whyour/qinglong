"""Regression tests for the exact archive helper embedded in the server."""
import io
import os
from pathlib import Path
import runpy
import tarfile
import tempfile
import unittest

helper = runpy.run_path(str(Path(__file__).resolve().parents[1] / "src/panel/operations/system/archive.py"))


class BackupLinks(unittest.TestCase):
    def test_member_limit(self):
        members = helper["Members"](["scripts"])
        for index in range(50000):
            members.check(tarfile.TarInfo(f"data/scripts/{index}"))
        members.validate()
        with self.assertRaisesRegex(ValueError, "invalid member"):
            members.check(tarfile.TarInfo("data/scripts/overflow"))

    def test_unpacked_byte_limit(self):
        # Exercise real member accounting without allocating a 2 GiB fixture.
        members = helper["Members"](["scripts"])
        for index, size in enumerate([2**30, 2**30 - 1, 1]):
            item = tarfile.TarInfo(f"data/scripts/{index}")
            item.size = size
            members.check(item)
        members.validate()
        self.assertEqual(members.remaining, 0)
        item = tarfile.TarInfo("data/scripts/overflow")
        item.size = 1
        with self.assertRaisesRegex(ValueError, "invalid size"):
            members.check(item)

    def test_restore(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cache = root / "dep_cache/node"
            module = cache / ".pnpm/module/node_modules/module"
            module.mkdir(parents=True)
            (module / "index.js").write_bytes(b"42")
            (cache / "module").symlink_to(".pnpm/module/node_modules/module")
            scripts = root / "scripts"
            (scripts / "sub").mkdir(parents=True)
            (scripts / "job").write_bytes(b"ok")
            (scripts / "sub/link").symlink_to("../job")
            os.link(scripts / "job", scripts / "copy")
            folders = ["scripts", "dep_cache"]
            helper["pack"](root / "data.tgz", root, folders)
            helper["unpack"](root, folders)
            self.assertEqual((root / "data/dep_cache/node/module/index.js").read_bytes(), b"42")
            self.assertEqual((root / "data/scripts/sub/link").read_bytes(), b"ok")
            self.assertEqual((root / "data/scripts/copy").read_bytes(), b"ok")

    def test_refused(self):
        for links in [
            [("scripts/link", "../../escape")],
            [("scripts/link", "/outside")],
            [("scripts/link", "../dep_cache/item")],
            [("scripts/link", "missing")],
            [("scripts/link", "a"), ("scripts/link/child", "../b")],
            [("scripts/link", "link")],
            [("scripts/a/back", "..")],
            [("scripts/a/link", "../b"), ("scripts/b/link", "../a")],
            [("scripts/link", "a"), ("scripts/chain", "link")],
            [("config/link", "target")],
            [("db/link", "target")],
        ]:
            with self.subTest(links=links), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                with tarfile.open(root / "data.tgz", "w:gz") as tar:
                    for name, link in links:
                        info = tarfile.TarInfo("data/" + name)
                        info.type = tarfile.SYMTYPE
                        info.linkname = link
                        tar.addfile(info)
                    for name in ("scripts/a", "scripts/b"):
                        info = tarfile.TarInfo("data/" + name)
                        info.type = tarfile.DIRTYPE
                        tar.addfile(info)
                    for name in ("config/target", "db/target", "dep_cache/item"):
                        info = tarfile.TarInfo("data/" + name)
                        info.size = 1
                        tar.addfile(info, io.BytesIO(b"x"))
                with self.assertRaises(ValueError):
                    helper["unpack"](root, ["config", "db", "dep_cache", "scripts"])
                self.assertFalse(any(p.is_symlink() for p in root.rglob("*")))

    def test_limit_includes_copied_hard_links(self):
        members = helper["Members"](["scripts"])
        target = tarfile.TarInfo("data/scripts/large")
        target.size = helper["MAX_BYTES"]
        members.check(target)
        copied = tarfile.TarInfo("data/scripts/copy")
        copied.type = tarfile.LNKTYPE
        copied.linkname = target.name
        members.check(copied)
        with self.assertRaises(ValueError):
            members.validate()


if __name__ == "__main__":
    unittest.main()
