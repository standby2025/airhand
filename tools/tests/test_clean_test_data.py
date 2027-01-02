import importlib.util
import os
from pathlib import Path
import tempfile
import unittest


spec = importlib.util.spec_from_file_location("clean_test_data", Path(__file__).resolve().parents[1] / "clean-test-data.py")
tool = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tool)


class CleanTestData(unittest.TestCase):
    def test_allowlist_and_readonly_preview(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            def old(parent, name):
                folder = parent / name
                folder.mkdir(parents=True)
                db = folder / "airhand.db"
                db.write_bytes(b"fixture")
                for path in [db, folder]:
                    os.utime(path, (1_000_000_000, 1_000_000_000))
                return folder

            base = root / "target/test-tmp"
            broker = old(base, "broker-" + "b" * 16)
            codes = old(root, "airhand-codes-test-" + "c" * 16)
            real = old(root / "data", "relay")
            unknown = old(base, "broker-" + "d" * 16)
            (unknown / "notes").touch()
            os.utime(unknown, (1_000_000_000, 1_000_000_000))
            recent = old(base, "broker-" + "e" * 16)
            (recent / "airhand.db").touch()
            linked = old(base, "broker-" + "f" * 16)
            os.link(linked / "airhand.db", root / "other")
            self.assertEqual(tool.clean(root, root, False), (2, 3, 14))
            self.assertTrue(broker.exists() and codes.exists())
            self.assertEqual(tool.clean(root, root, True), (2, 3, 14))
            self.assertFalse(broker.exists() or codes.exists())
            for directory in [real, unknown, recent, linked]:
                self.assertTrue((directory / "airhand.db").exists())
