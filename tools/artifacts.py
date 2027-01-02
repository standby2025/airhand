"""Prepare ignored development artifacts; never move or delete previous captures.

    python tools/artifacts.py
    python tools/artifacts.py --copy-screenshots

Only the second command reads target/{shots,ui-preview}. It keeps source
subdirectories under artifacts/screenshots/, skips identical copies and
numbers other collisions. Nothing here is needed to build or run Airhand.
"""
import argparse
import filecmp
from itertools import count
import os
from pathlib import Path
import shutil
import stat


ROOT = Path(__file__).resolve().parents[1]
BUCKETS = ("screenshots", "benchmarks", "reports", "logs")
IMAGES = {".png", ".jpg", ".jpeg", ".webp", ".bmp", ".gif", ".avif", ".tif", ".tiff"}


def _kind(path):
    try:
        info = path.lstat()
    except FileNotFoundError:
        return None
    # No symlinks, Windows junctions/other reparse points, hard-linked
    # files or special files on either side of a copy.
    if os.name == "nt" and info.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        return "other"
    if stat.S_ISDIR(info.st_mode):
        return "dir"
    if stat.S_ISREG(info.st_mode) and info.st_nlink == 1:
        return "file"
    return "other"


def _directory(path):
    try:
        path.mkdir(mode=0o700)
    except FileExistsError:
        if _kind(path) != "dir":
            raise
    return path


def artifact_dir(bucket, root=ROOT):
    if bucket not in BUCKETS:
        raise ValueError(f"Unknown artifact directory: {bucket}")
    return _directory(_directory(root / "artifacts") / bucket)


def _images(folder):
    for item in sorted(folder.iterdir()):
        kind = _kind(item)
        if kind == "dir":
            yield from _images(item)
        elif kind == "file" and item.suffix.lower() in IMAGES:
            yield item


def _copy_once(source, folder):
    def private_file(path, flags):
        return os.open(path, flags, 0o600)

    for index in count():
        name = f"{source.stem}-{index}{source.suffix}" if index else source.name
        dest = folder / name
        kind = _kind(dest)
        if kind is not None:
            if kind == "file" and filecmp.cmp(source, dest, shallow=False):
                return False
            continue
        try:
            with source.open("rb") as src, open(dest, "xb", opener=private_file) as out:
                shutil.copyfileobj(src, out)
            return True
        except FileExistsError:
            continue  # Another copy won the exclusive create.


def copy_screenshots(root=ROOT):
    target = root / "target"
    if _kind(target) != "dir":
        return 0
    copied = 0
    screenshots = artifact_dir("screenshots", root)
    for name in ("shots", "ui-preview"):
        if _kind(target / name) != "dir":
            continue
        for source in _images(target / name):
            folder = screenshots
            for part in source.parent.relative_to(target).parts:
                folder = _directory(folder / part)
            copied += _copy_once(source, folder)
    return copied


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter,
                                     allow_abbrev=False)
    parser.add_argument("--copy-screenshots", action="store_true",
                        help="copy previous project screenshots without replacing any files")
    args = parser.parse_args()
    for bucket in BUCKETS:
        print(artifact_dir(bucket).relative_to(ROOT))
    if args.copy_screenshots:
        print(f"Copied {copy_screenshots()} new screenshots.")
