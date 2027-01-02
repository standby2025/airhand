use std::path::{Path, PathBuf};

#[cfg(unix)]
use anyhow::Context;
use anyhow::{Result, ensure};

/// A single immutable snapshot shared by the GPUI shell, host and profile.
#[derive(Debug, Clone)]
pub struct DesktopPaths {
    pub controller: PathBuf,
    pub preferences: PathBuf,
    pub host: PathBuf,
    pub cache: PathBuf,
    pub logs: PathBuf,
    pub runtime: PathBuf,
}

#[cfg(unix)]
fn absolute(base: Option<PathBuf>) -> Result<PathBuf> {
    base.filter(|p| p.is_absolute())
        .context("could not determine an absolute user data directory")
}

#[cfg(windows)]
fn user_config() -> Result<PathBuf> {
    Ok(crate::machine::local_app_data()?.join("Airhand"))
}

#[cfg(target_os = "macos")]
fn user_config() -> Result<PathBuf> {
    Ok(absolute(dirs::data_local_dir())?.join("Airhand"))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn user_config() -> Result<PathBuf> {
    Ok(absolute(dirs::config_dir())?.join("airhand"))
}

pub fn user_host_dir() -> Result<PathBuf> {
    Ok(user_config()?.join("host"))
}

pub fn runtime_dir() -> Result<PathBuf> {
    #[cfg(windows)]
    return Ok(user_config()?.join("runtime"));
    #[cfg(unix)]
    {
        if let Some(dir) = dirs::runtime_dir().filter(|p| p.is_absolute()) {
            return Ok(dir.join("airhand"));
        }
        let temp = absolute(Some(std::env::temp_dir()))?;
        Ok(temp.join(format!("airhand-{}", unsafe { libc::geteuid() })))
    }
}

impl DesktopPaths {
    pub fn for_user() -> Result<Self> {
        let base = user_config()?;
        #[cfg(windows)]
        let (data, cache, logs) = (base.clone(), base.join("cache"), base.join("logs"));
        #[cfg(target_os = "macos")]
        let (data, cache, logs) = (
            base.clone(),
            absolute(dirs::cache_dir())?.join("Airhand"),
            absolute(dirs::home_dir())?.join("Library/Logs/Airhand"),
        );
        #[cfg(not(any(windows, target_os = "macos")))]
        let (data, cache, logs) = (
            absolute(dirs::data_local_dir())?.join("airhand"),
            absolute(dirs::cache_dir())?.join("airhand"),
            absolute(dirs::state_dir())?.join("airhand/logs"),
        );
        // The innermost store also checks its own directory. Do not allow an
        // application-root junction/link to redirect all stores in one go.
        for dir in [&data, &base] {
            match dir.symlink_metadata() {
                Ok(meta) => ensure!(
                    meta.is_dir() && !crate::is_link(&meta),
                    "unsafe application data root: {}",
                    dir.display()
                ),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
        }
        Ok(Self {
            controller: data.join("controller"),
            preferences: base.join("preferences"),
            host: base.join("host"),
            cache,
            logs,
            runtime: runtime_dir()?,
        })
    }

    /// No lookups in an actual user profile.
    pub fn isolated(root: &Path) -> Result<Self> {
        ensure!(root.is_absolute(), "test profile must be absolute");
        Ok(Self {
            controller: root.join("controller"),
            preferences: root.join("preferences"),
            host: root.join("host"),
            cache: root.join("cache"),
            logs: root.join("logs"),
            runtime: root.join("runtime"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_profile_has_no_external_paths() {
        let root = tempfile::tempdir().unwrap();
        let p = DesktopPaths::isolated(root.path()).unwrap();
        let dirs = [
            p.controller,
            p.preferences,
            p.host,
            p.cache,
            p.logs,
            p.runtime,
        ];
        for (i, dir) in dirs.iter().enumerate() {
            assert_eq!(dir.parent(), Some(root.path()));
            assert!(!dirs[..i].contains(dir));
            assert!(!dir.exists());
        }
        assert!(DesktopPaths::isolated(Path::new("relative")).is_err());
    }
}
