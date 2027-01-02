use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Write},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use tempfile::NamedTempFile;

pub fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Junctions aren't necessarily reported as symlinks.
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

/// Do not chmod existing directories (e.g. a user-selected export destination).
fn ensure_dir(path: &Path) -> Result<Metadata> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_dir() && !is_link(&meta),
        "not a regular directory: {}",
        path.display()
    );
    Ok(meta)
}

/// For application-owned directories, including predictable names in /tmp.
/// On Windows user directories inherit the user's profile ACL. Machine data
/// must additionally go through `machine::ensure_host_dir`.
pub fn ensure_private_dir(path: &Path) -> Result<()> {
    let meta = ensure_dir(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
            "expected a private directory owned by the current user (0700): {}",
            path.display()
        );
    }
    #[cfg(not(unix))]
    let _ = meta;
    Ok(())
}

/// Existing service directories may be 0755. Never chmod them; new files and
/// directories are private. An explicit bind mount may belong to another UID.
#[cfg(any(feature = "services", test))]
pub(super) fn ensure_data_dir(path: &Path, explicit: bool) -> Result<()> {
    if !path.try_exists()? {
        return ensure_private_dir(path);
    }
    let meta = ensure_dir(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            explicit || meta.uid() == unsafe { libc::geteuid() },
            "service data directory is not owned by the current user: {}",
            path.display()
        );
        ensure!(
            meta.mode() & 0o022 == 0
                || (meta.mode() & 0o1000 != 0
                    && (meta.uid() == 0 || meta.uid() == unsafe { libc::geteuid() })),
            "refusing an unprotected writable data directory: {}",
            path.display()
        );
    }
    #[cfg(not(unix))]
    let _ = (meta, explicit);
    Ok(())
}

fn regular(path: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(
                meta.is_file() && !is_link(&meta),
                "not a regular file: {}",
                path.display()
            );
            Ok(Some(meta))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn options() -> OpenOptions {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    opts
}

pub fn read_regular(path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
    let Some(meta) = regular(path)? else {
        return Ok(None);
    };
    ensure!(meta.len() <= limit, "file too large: {}", path.display());
    let file = options().open(path)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file() && !is_link(&meta), "not a regular file");
    let mut data = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut data)?;
    ensure!(
        data.len() as u64 <= limit,
        "file too large: {}",
        path.display()
    );
    Ok(Some(data))
}

/// Hold the returned guard over a full read/modify/write transaction. Never
/// unlink the lock while writers are active: this could create two lock inodes.
pub fn lock_directory(dir: &Path) -> Result<File> {
    ensure_private_dir(dir)?;
    let lock = dir.join(".write.lock");
    regular(&lock)?;
    let file = options().write(true).create(true).open(lock)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file() && !is_link(&meta), "invalid directory lock");
    file.lock()?;
    Ok(file)
}

fn publish(path: &Path, data: &[u8], replace: bool) -> Result<()> {
    let parent = path.parent().context("expected a file path")?;
    let dir = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    ensure_dir(dir)?;
    if !replace && regular(path)?.is_some() {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
    }
    if replace {
        regular(path)?;
    }
    // Same filesystem, unique name and RAII cleanup. tempfile creates 0600
    // files on Unix; set the mode explicitly even with a restrictive umask.
    let mut temp = NamedTempFile::new_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    temp.write_all(data)?;
    temp.as_file().sync_all()?;
    if replace {
        temp.persist(path)
    } else {
        temp.persist_noclobber(path)
    }
    .map_err(|e| e.error)?;
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    Ok(())
}

/// Atomic replacement. Use `lock_directory` as well if merging old contents.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    publish(path, data, true).with_context(|| format!("cannot write {}", path.display()))
}

/// Atomic creation. A concurrent writer's destination is never replaced.
pub fn write_new(path: &Path, data: &[u8]) -> Result<()> {
    publish(path, data, false).with_context(|| format!("cannot create {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exclusive_creation_and_bounded_reads() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("user");
        let path = dir.join("prefs");
        let _lock = lock_directory(&dir).unwrap();
        assert_eq!(read_regular(&path, 4).unwrap(), None);
        write_new(&path, b"1234").unwrap();
        assert!(write_new(&path, b"changed").is_err());
        assert_eq!(read_regular(&path, 4).unwrap().unwrap(), b"1234");
        assert!(read_regular(&path, 3).is_err());
        write_atomic(&path, b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(dir.read_dir().unwrap().count(), 2);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
            assert_eq!(dir.metadata().unwrap().mode() & 0o777, 0o700);
        }
    }

    #[test]
    fn directory_transactions_prevent_lost_updates() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("store");
        let path = dir.join("count");
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    let _guard = lock_directory(&dir).unwrap();
                    let old = read_regular(&path, 1).unwrap().unwrap_or(vec![0]);
                    write_atomic(&path, &[old[0] + 1]).unwrap();
                });
            }
        });
        assert_eq!(fs::read(path).unwrap(), [8]);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_links_and_public_runtime_directories() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = tempfile::tempdir().unwrap();
        let link = root.path().join("link");
        symlink(root.path().join("secret"), &link).unwrap();
        assert!(write_atomic(&link, b"x").is_err());
        assert!(read_regular(&link, 4).is_err());
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(ensure_private_dir(root.path()).is_err());
        assert!(ensure_data_dir(root.path(), false).is_ok());
        assert!(ensure_data_dir(root.path(), true).is_ok());
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o777)).unwrap();
        assert!(ensure_data_dir(root.path(), false).is_err());
        assert!(ensure_data_dir(root.path(), true).is_err());
    }
}
