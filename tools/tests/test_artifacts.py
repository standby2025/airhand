"""Exercise the artifact helpers only in synthetic temporary trees."""
import os
from pathlib import Path
import tempfile
import unittest

from tools.artifacts import BUCKETS, artifact_dir, copy_screenshots


class Artifacts(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def test_empty_project_and_scoped_buckets(self):
        self.assertEqual(copy_screenshots(self.root), 0)
        for bucket in BUCKETS:
            self.assertEqual(artifact_dir(bucket, self.root), self.root / "artifacts" / bucket)
        with self.assertRaises(ValueError):
            artifact_dir("../out", self.root)

    def test_only_images_preserving_names_collisions_and_sources(self):
        target = self.root / "target"
        for name in ("shots", "ui-preview", "unrelated"):
            folder = target / name / "nested"
            folder.mkdir(parents=True)
            (folder / "example.PNG").write_bytes(b"fixture")
            (folder / "notes.txt").write_bytes(b"not an image")
        out = artifact_dir("screenshots", self.root)
        existing = out / "shots/nested/example.PNG"
        existing.parent.mkdir(parents=True)
        existing.write_bytes(b"earlier")
        self.assertEqual(copy_screenshots(self.root), 2)
        self.assertEqual(copy_screenshots(self.root), 0)
        self.assertEqual(existing.read_bytes(), b"earlier")
        copy = existing.with_name("example-1.PNG")
        self.assertEqual(copy.read_bytes(), b"fixture")
        if os.name == "posix":
            self.assertEqual(copy.stat().st_mode & 0o077, 0)
        self.assertEqual((out / "ui-preview/nested/example.PNG").read_bytes(), b"fixture")
        self.assertEqual((target / "shots/nested/example.PNG").read_bytes(), b"fixture")
        self.assertFalse((out / "unrelated").exists())
        self.assertFalse(list(out.rglob("*.txt")))

    def test_does_not_follow_directory_links(self):
        folder = self.root / "target/shots"
        folder.mkdir(parents=True)
        outside = self.root / "outside"
        outside.mkdir()
        (outside / "ignored.png").write_bytes(b"fixture")
        try:
            (folder / "link").symlink_to(outside, target_is_directory=True)
        except OSError as error:
            self.skipTest(f"directory symlink unavailable: {error}")
        self.assertEqual(copy_screenshots(self.root), 0)
        (folder / "example.png").write_bytes(b"fixture")
        (artifact_dir("screenshots", self.root) / "shots").symlink_to(outside, target_is_directory=True)
        with self.assertRaises(FileExistsError):
            copy_screenshots(self.root)
        self.assertFalse((outside / "example.png").exists())


if __name__ == "__main__":
    unittest.main()
