//! The installed image has two very different jobs. Non-UI commands are
//! dispatched before this module, including SCM, SYSTEM agent and helpers.
//! A portable binary is a controller until explicitly asked to share.
use airhand_host::{config, local, single_instance};
use airhand_paths::DesktopPaths;
use anyhow::{Context, Result, ensure};
use std::{path::Path, sync::OnceLock};

static STORAGE: OnceLock<(DesktopPaths, StartupMode)> = OnceLock::new();

/// Inspect the launch Apple event on the main thread. Having a login item
/// registered does not mean that this invocation came from that login item.
#[cfg(target_os = "macos")]
pub(crate) fn login_launch() -> bool {
    use objc2::{class, msg_send, runtime::AnyObject};
    if std::env::args_os().any(|arg| arg == "--host") {
        return false;
    }
    // SAFETY: synchronous queries on AppKit's launch thread; all returned
    // objects are borrowed for the duration of this event only.
    unsafe {
        let manager: *mut AnyObject =
            msg_send![class!(NSAppleEventManager), sharedAppleEventManager];
        let event: *mut AnyObject = msg_send![manager, currentAppleEvent];
        if event.is_null() {
            return false;
        }
        let id: u32 = msg_send![event, eventID];
        if id != u32::from_be_bytes(*b"oapp") {
            return false;
        }
        let property: *mut AnyObject =
            msg_send![event, paramDescriptorForKeyword: u32::from_be_bytes(*b"prdt")];
        if property.is_null() {
            return false;
        }
        let source: u32 = msg_send![property, enumCodeValue];
        source == u32::from_be_bytes(*b"lgit")
    }
}

pub fn paths() -> &'static DesktopPaths {
    storage().0
}

pub fn storage() -> (&'static DesktopPaths, StartupMode) {
    let (paths, mode) = STORAGE
        .get()
        .expect("storage selected before opening the console");
    (paths, *mode)
}

pub(crate) fn select_storage(mode: StartupMode) -> Result<()> {
    let paths = if mode.isolated {
        let root =
            std::env::var_os("AIRHAND_TEST_PROFILE").context("missing isolated test directory")?;
        DesktopPaths::isolated(Path::new(&root))?
    } else {
        let paths = DesktopPaths::for_user()?;
        #[cfg(windows)]
        let paths = {
            let mut paths = paths;
            if mode.install == Installation::Service {
                airhand_paths::machine::check_host_dir()?;
                paths.host = airhand_paths::machine::host_dir()?;
            }
            paths
        };
        paths
    };
    config::select_directory(&paths.host)?;
    STORAGE
        .set((paths, mode))
        .map_err(|_| anyhow::anyhow!("storage already selected"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Installation {
    Portable,
    User,
    Service,
    #[cfg(not(windows))]
    SystemPackage,
}

impl Installation {
    fn detect() -> Self {
        #[cfg(windows)]
        {
            use airhand_host::winsvc;
            if winsvc::installed_here() {
                return Self::Service;
            }
            if winsvc::user::installed_here() {
                return Self::User;
            }
        }
        #[cfg(target_os = "linux")]
        if std::env::current_exe().is_ok_and(|p| p == std::path::Path::new("/usr/bin/airhand")) {
            return Self::SystemPackage;
        }
        #[cfg(target_os = "macos")]
        if airhand_host::login_item::bundle().is_some() {
            return Self::SystemPackage;
        }
        Self::Portable
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartupMode {
    pub install: Installation,
    pub share: bool,
    pub background: bool,
    pub resident: bool,
    pub isolated: bool,
}

impl StartupMode {
    fn select(install: Installation, args: &[&str], isolated: bool) -> Result<Self> {
        let (share, background) = match args {
            [] => (install != Installation::Portable && !isolated, false),
            ["--controller"] => (false, false),
            ["--host"] => (true, false),
            ["--background"] if install != Installation::Portable => (true, true),
            ["--host", "--background"] => (true, true),
            _ => anyhow::bail!("usage: airhand [--controller | --host [--background]]"),
        };
        ensure!(
            !isolated || !share,
            "test profiles cannot share this desktop"
        );
        Ok(Self {
            install,
            share,
            background,
            resident: share && (install != Installation::Portable || background),
            isolated,
        })
    }

    pub fn service(self) -> bool {
        self.share && self.install == Installation::Service
    }
}

pub struct Startup {
    pub mode: StartupMode,
    pub instance: Option<single_instance::Guard>,
}

impl Startup {
    pub fn prepare() -> Result<Option<Self>> {
        let isolated = std::env::var_os("AIRHAND_TEST_PROFILE").is_some()
            || std::env::var_os("AIRHAND_QPC_BENCH_V1").is_some();
        ensure!(
            !isolated || cfg!(any(debug_assertions, feature = "loopback-bench")),
            "test profiles require a debug or benchmark build"
        );
        let args = std::env::args().skip(1).collect::<Vec<_>>();
        let mut args = args.iter().map(String::as_str).collect::<Vec<_>>();
        // LaunchServices can pass a process serial number on older systems.
        #[cfg(target_os = "macos")]
        args.retain(|s| !s.starts_with("-psn_"));
        if args.is_empty()
            && cfg!(debug_assertions)
            && std::env::var_os("AIRHAND_DEV_CONTROLLER").is_some()
        {
            args.push("--controller");
        }
        let install = if isolated {
            Installation::Portable
        } else {
            Installation::detect()
        };
        let mode = StartupMode::select(install, &args, isolated)?;
        select_storage(mode)?;
        if !mode.share {
            return Ok(Some(Self {
                mode,
                instance: None,
            }));
        }
        // Never use the GUI as a second, elevated copy of the service.
        local::check_desktop_user()?;
        #[cfg(windows)]
        {
            use airhand_host::winsvc;
            if !mode.service() && winsvc::service_present() {
                if install == Installation::User {
                    winsvc::user::step_aside();
                    return Ok(None);
                }
                anyhow::bail!("Airhand is installed as a service; open the installed copy");
            }
            if mode.service() {
                ensure!(
                    config::read_text().is_some(),
                    "cannot read machine configuration; repair the installation"
                );
            }
            // Ignore stale login items. Opening its pipe could authorize a
            // service configured to wait for a *manual* interactive login.
            if mode.background && install != Installation::Portable && !winsvc::install_autostart()?
            {
                return Ok(None);
            }
            if !mode.service() {
                airhand_host::runtime::capture::ignore_gpu_preference();
            }
        }
        let Some(instance) = single_instance::acquire(!mode.background) else {
            return Ok(None);
        };
        if !mode.service() {
            config::ensure_file()?;
            config::check_host_profile()?;
            config::keep_file();
        }
        #[cfg(windows)]
        {
            // Prime the public service snapshot off the GPUI event loop too.
            // Reconcile the per-user login item before the tray accepts edits,
            // so a delayed startup write cannot undo a user's first change.
            let settings = config::settings();
            if mode.install == Installation::User
                && let Err(e) = airhand_host::winsvc::user::apply_autostart(settings.autostart)
            {
                tracing::warn!("cannot apply login preference: {e:#}");
            }
        }
        Ok(Some(Self {
            mode,
            instance: Some(instance),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{Installation::*, *};

    #[test]
    fn installation_not_arguments_selects_the_privilege_boundary() {
        for install in [Portable, User, Service] {
            let mode = StartupMode::select(install, &[], false).unwrap();
            assert_eq!(mode.share, install != Portable);
            assert_eq!(mode.resident, install != Portable);
            assert!(!mode.background);
            assert_eq!(mode.service(), install == Service);
            let explicit = StartupMode::select(install, &["--host"], false).unwrap();
            assert_eq!(explicit.service(), install == Service);
            assert!(explicit.share);
            assert!(
                !StartupMode::select(install, &["--controller"], false)
                    .unwrap()
                    .share
            );
            assert!(StartupMode::select(install, &["--tray"], false).is_err());
            assert!(StartupMode::select(install, &["--unknown"], false).is_err());
        }
    }

    #[test]
    fn autostart_and_isolation_are_fail_closed() {
        assert!(StartupMode::select(Portable, &["--background"], false).is_err());
        assert!(
            StartupMode::select(User, &["--background"], false)
                .unwrap()
                .background
        );
        assert!(
            StartupMode::select(Service, &["--background"], false)
                .unwrap()
                .service()
        );
        assert!(StartupMode::select(Service, &["--controller", "--background"], false).is_err());
        assert!(StartupMode::select(User, &["--host"], true).is_err());
        assert!(StartupMode::select(Service, &["--background"], true).is_err());
        assert!(!StartupMode::select(Service, &[], true).unwrap().share);
        assert!(
            !StartupMode::select(Portable, &["--host"], false)
                .unwrap()
                .resident
        );
    }
}
