//! Bind this process to exactly one current host directory before reading settings.
use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use airhand_paths::{lock_directory, read_regular};
use anyhow::{Context, Result, ensure};

static DIRECTORY: OnceLock<PathBuf> = OnceLock::new();
#[cfg(windows)]
static MACHINE: OnceLock<PathBuf> = OnceLock::new();

#[cfg(windows)]
pub(crate) fn select_machine() -> Result<()> {
    let host = airhand_paths::machine::host_dir()?;
    select_directory(&host)?;
    MACHINE.get_or_init(|| host);
    Ok(())
}

pub fn select_directory(dir: &Path) -> Result<()> {
    ensure!(dir.is_absolute(), "host storage must be absolute");
    ensure!(
        DIRECTORY.get_or_init(|| dir.to_owned()) == dir,
        "cannot change the host account during startup"
    );
    Ok(())
}

#[cfg(not(test))]
pub(super) fn directory() -> Option<&'static Path> {
    DIRECTORY.get().map(PathBuf::as_path)
}

pub(super) fn text_at(path: &Path) -> Result<Option<String>> {
    read_regular(path, 32 * 1024 * 1024)?
        .map(String::from_utf8)
        .transpose()
        .map_err(|_| anyhow::anyhow!("invalid config.toml encoding"))
}

pub(crate) fn lock(path: &Path) -> Result<File> {
    let dir = path.parent().context("invalid host path")?;
    #[cfg(windows)]
    if MACHINE.get().is_some_and(|host| host == dir) {
        airhand_paths::machine::ensure_host_dir()?;
    }
    lock_directory(dir)
}
