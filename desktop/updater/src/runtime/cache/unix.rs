//! Descriptor-relative operations: no path-based reopening of checked parents.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use rustix::fs::{self, AtFlags, FileType, Mode, OFlags, RenameFlags};
use rustix::io::Errno;

use super::{Create, Dir, Identity, Kind, Purpose, unsafe_entry};

const FLAGS: OFlags = OFlags::CLOEXEC.union(OFlags::NOFOLLOW);

pub(super) fn open_dir(
    parent: Option<&Dir>,
    path: &Path,
    kind: Kind,
    create: Create,
) -> io::Result<File> {
    let flags = FLAGS | OFlags::DIRECTORY | OFlags::RDONLY;
    let Some(parent) = parent else {
        return Ok(fs::open("/", flags, Mode::empty())?.into());
    };
    let name = path.file_name().ok_or_else(unsafe_entry)?;
    let mkdir = || fs::mkdirat(&parent.file, name, Mode::RWXU);
    let open = || fs::openat(&parent.file, name, flags, Mode::empty());
    if create == Create::Exclusive {
        mkdir()?;
    }
    let dir: File = match open() {
        Err(Errno::NOENT) if create == Create::IfMissing => {
            match mkdir() {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(e) => return Err(e.into()),
            }
            open()?
        }
        result => result?,
    }
    .into();
    if kind != Kind::Ancestor {
        check_owner(&dir, if kind == Kind::Cache { 0o022 } else { 0o077 })?;
    }
    Ok(dir)
}

fn check_owner(file: &File, forbidden: u32) -> io::Result<()> {
    let meta = file.metadata()?;
    // SAFETY: geteuid has no preconditions.
    if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & forbidden != 0 {
        return Err(unsafe_entry());
    }
    Ok(())
}

pub(super) fn names(dir: &Dir) -> io::Result<impl Iterator<Item = io::Result<OsString>>> {
    Ok(fs::Dir::read_from(&dir.file)?.filter_map(|result| {
        let entry = match result {
            Ok(entry) => entry,
            Err(e) => return Some(Err(e.into())),
        };
        let name = entry.file_name().to_bytes();
        if name == b"." || name == b".." {
            return None;
        }
        Some(Ok(OsStr::from_bytes(name).to_owned()))
    }))
}

pub(super) fn open_file(dir: &Dir, name: &str, purpose: Purpose) -> io::Result<File> {
    let flags = if purpose == Purpose::New {
        OFlags::CREATE | OFlags::EXCL | OFlags::RDWR
    } else {
        let entry = fs::statat(&dir.file, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(entry.st_mode) != FileType::RegularFile {
            return Err(unsafe_entry());
        }
        // Do not hang if a FIFO is substituted between statat and openat.
        OFlags::RDONLY | OFlags::NONBLOCK
    };
    let file: File = fs::openat(&dir.file, name, FLAGS | flags, Mode::RUSR | Mode::WUSR)?.into();
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(unsafe_entry());
    }
    check_owner(&file, 0o077)?;
    Ok(file)
}

pub(super) fn identity(file: &File) -> io::Result<Identity> {
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

fn same_entry(parent: &Dir, name: &OsStr, file: &File) -> io::Result<()> {
    let entry = fs::statat(&parent.file, name, AtFlags::SYMLINK_NOFOLLOW)?;
    let held = fs::fstat(file)?;
    if entry.st_dev != held.st_dev || entry.st_ino != held.st_ino {
        return Err(unsafe_entry());
    }
    Ok(())
}

pub(super) fn check_path(dir: &Dir) -> io::Result<()> {
    if let Some(parent) = &dir.parent {
        check_path(parent)?;
        same_entry(parent, dir.name(), &dir.file)?;
    }
    Ok(())
}

pub(super) fn publish(dir: &Dir, from: &str, to: &str) -> io::Result<()> {
    fs::renameat_with(&dir.file, from, &dir.file, to, RenameFlags::NOREPLACE)?;
    Ok(())
}

pub(super) fn unlink(dir: &Dir, name: &str, file: &File) -> io::Result<()> {
    same_entry(dir, OsStr::new(name), file)?;
    fs::unlinkat(&dir.file, name, AtFlags::empty())?;
    Ok(())
}

pub(super) fn rmdir(dir: &Dir) -> io::Result<()> {
    same_entry(dir.parent(), dir.name(), &dir.file)?;
    fs::unlinkat(&dir.parent().file, dir.name(), AtFlags::REMOVEDIR)?;
    Ok(())
}
