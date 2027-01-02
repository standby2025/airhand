"""Preview retired Rust test fixtures. No service data directories are scanned.

After stopping all test processes, add --apply --tests-stopped to remove
only recognized fixtures older than 24 hours. Never pass a data directory.
"""
import argparse
import os
from pathlib import Path
import re
import stat
import tempfile
import time


ROOT = Path(__file__).resolve().parents[1]
NAMES = {"airhand.db", "airhand.db-shm", "airhand.db-wal"}
GRACE = 24 * 60 * 60


def ordinary(path, directory):
    info = path.lstat()
    if getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        return False
    if os.name == "posix" and info.st_uid != os.geteuid():
        return False
    return stat.S_ISDIR(info.st_mode) if directory else stat.S_ISREG(info.st_mode) and info.st_nlink == 1


def snapshot(folder, allowed, cutoff):
    if not ordinary(folder, True):
        return None
    entries = list(folder.iterdir())
    if not entries or not {p.name for p in entries} <= allowed:
        return None
    files = {}
    for item in entries:
        if not ordinary(item, False):
            return None
        info = item.lstat()
        if info.st_mtime >= cutoff:
            return None
        files[item] = (info.st_dev, info.st_ino, info.st_mtime_ns, info.st_size)
    return files


def clean(root, temporary, apply):
    cutoff = time.time() - GRACE
    eligible = skipped = total = 0
    stores = [(temporary, "airhand-codes-test-", NAMES | {"corrupt.db"})]
    build = root / "target"
    if build.exists() and ordinary(build, True):
        stores.append((build / "test-tmp", "broker-", NAMES))
    for base, prefix, allowed in stores:
        if not base.exists() or base.is_symlink() or not base.is_dir():
            continue
        if getattr(base.lstat(), "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            continue
        for folder in base.glob(prefix + "*"):
            if not re.fullmatch(prefix + "[0-9a-f]{16}", folder.name):
                continue
            try:
                files = snapshot(folder, allowed, cutoff)
                if not files or folder.lstat().st_mtime >= cutoff:
                    skipped += 1
                    continue
                if apply:
                    if snapshot(folder, allowed, cutoff) != files:
                        skipped += 1
                        continue
                    # No recursive removal, even for a seemingly empty tree.
                    for path in files:
                        path.unlink()
                    folder.rmdir()
                eligible += 1
                total += sum(entry[-1] for entry in files.values())
            except OSError:
                skipped += 1
    return eligible, skipped, total


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    cli.add_argument("--apply", action="store_true")
    cli.add_argument("--tests-stopped", action="store_true")
    args = cli.parse_args()
    if args.apply and not args.tests_stopped:
        cli.error("--apply requires --tests-stopped")
    count, skipped, size = clean(ROOT, Path(tempfile.gettempdir()), args.apply)
    print(f"{'Removed' if args.apply else 'Dry run, eligible'}: {count} test folders ({size} bytes); skipped: {skipped}")
