use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

/// Paths are resolved before any data is created so the web console can
/// verify that its private files are outside the public document root.
#[derive(Debug)]
pub struct ServicePaths {
    pub root: PathBuf,
    explicit: bool,
}

impl ServicePaths {
    pub fn prepare(&self) -> Result<()> {
        crate::storage::ensure_data_dir(&self.root, self.explicit)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Service {
    Relay,
    Web,
}

impl Service {
    fn location(self) -> (&'static str, &'static str) {
        match self {
            Self::Relay => ("AIRHAND_RELAY_DATA_DIR", "relay"),
            Self::Web => ("AIRHAND_WEB_DATA_DIR", "web"),
        }
    }

    pub fn paths(self) -> Result<ServicePaths> {
        let (key, _) = self.location();
        if let Some(base) = std::env::var_os(key) {
            let root = PathBuf::from(base);
            ensure!(root.is_absolute(), "{key} must be an absolute directory");
            return Ok(ServicePaths {
                root,
                explicit: true,
            });
        }
        Ok(ServicePaths {
            root: self.default_dir(&std::env::current_exe()?)?,
            explicit: false,
        })
    }

    fn default_dir(self, exe: &Path) -> Result<PathBuf> {
        if let Some(repo) = checkout(exe) {
            let (_, name) = self.location();
            return Ok(repo.join("data").join(name));
        }
        Ok(exe
            .parent()
            .context("missing executable directory")?
            .join("data"))
    }
}

/// Only recognize this repository's Cargo layout, not an arbitrary installed
/// directory named `target`. Production paths never depend on cwd.
fn checkout(exe: &Path) -> Option<&Path> {
    let target = exe.ancestors().find(|p| p.ends_with("target"))?;
    let base = target.parent()?;
    [
        Some(base),
        base.ends_with("web").then(|| base.parent()).flatten(),
    ]
    .into_iter()
    .flatten()
    .find(|root| {
        root.join("crates/airhand-paths/Cargo.toml").is_file()
            && root.join("server/Cargo.toml").is_file()
            && root.join("web/Cargo.toml").is_file()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn persistent_checkout_data_is_independent_of_build_profile() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        for profile in ["debug", "release"] {
            let bin = root.join("target").join(profile);
            assert_eq!(
                Service::Relay
                    .default_dir(&bin.join("airhand-server"))
                    .unwrap(),
                root.join("data/relay")
            );
            for bin in [bin, root.join("web/target").join(profile)] {
                assert_eq!(
                    Service::Web.default_dir(&bin.join("airhand-web")).unwrap(),
                    root.join("data/web")
                );
            }
        }
    }

    #[test]
    fn standalone_services_use_data_beside_the_binary() {
        let temp = tempfile::tempdir().unwrap();
        for (service, subdir) in [(Service::Relay, "relay"), (Service::Web, "web")] {
            let dir = temp.path().join("target").join(subdir);
            let data = service.default_dir(&dir.join("airhand")).unwrap();
            assert_eq!(data, dir.join("data"));
            assert!(!data.exists());
        }
    }
}
