//! A published OEM INF is not an installed application, nor necessarily
//! bound to a device. Resolve names through SetupAPI, not localized output
//! from pnputil. No path supplied by the UI is used for driver operations.
use super::Kind;
use airhand_host::runtime::virtual_display::DisplayDevice;
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Devices::DeviceAndDriverInstallation::*, System::SystemInformation::GetSystemDirectoryW,
    },
    core::{HSTRING, PCWSTR, w},
};
use winreg::{RegKey, enums::HKEY_LOCAL_MACHINE};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Role {
    Display,
    Controller,
    Filter,
}

impl Role {
    fn file(self) -> &'static str {
        match self {
            Self::Display => "mttvdd.inf",
            Self::Controller => "usbip2_ude.inf",
            Self::Filter => "usbip2_filter.inf",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Driver {
    pub role: Role,
    pub oem: String,
    pub version: String,
    pub usage: Usage,
    path: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Usage {
    Bound,
    Protected,
    Other,
}

impl Driver {
    pub fn vdd_directory(&self) -> Result<&Path> {
        ensure!(
            self.role == Role::Display && published(&self.path)? == self.oem,
            "invalid VDD package"
        );
        self.path.parent().context("missing driver directory")
    }

    pub fn remove(&self) -> Result<()> {
        ensure!(
            self.usage == Usage::Other && published(&self.path)? == self.oem,
            "driver changed or in use"
        );
        // No FORCEDELETE: Windows checks even disconnected device bindings.
        unsafe { SetupUninstallOEMInfW(&HSTRING::from(&self.oem), 0, None).ok()? };
        Ok(())
    }
}

fn text(buf: &[u16]) -> String {
    String::from_utf16_lossy(buf.split(|&c| c == 0).next().unwrap_or_default())
}

fn published(path: &Path) -> Result<String> {
    let mut buf = [0u16; 1024];
    unsafe { SetupGetInfPublishedNameW(&HSTRING::from(path), &mut buf, None)? };
    let name = Path::new(&text(&buf))
        .file_name()
        .context("missing published name")?
        .to_string_lossy()
        .to_ascii_lowercase();
    let digits = name
        .strip_prefix("oem")
        .and_then(|s| s.strip_suffix(".inf"))
        .unwrap_or("");
    ensure!(
        !digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit()),
        "not an OEM driver"
    );
    Ok(name)
}

pub(super) fn version(path: &Path) -> Result<String> {
    let mut buf = [0u16; 64];
    // DriverVer = date,major.minor.revision.build. Use the INF parser for
    // both encodings, whitespace and comments. Close even on parse failure.
    unsafe {
        let inf = SetupOpenInfFileW(&HSTRING::from(path), PCWSTR::null(), INF_STYLE_WIN4, None);
        ensure!(inf as isize != -1, "cannot open driver INF");
        let mut line = INFCONTEXT::default();
        let result = SetupFindFirstLineW(inf, w!("Version"), w!("DriverVer"), &mut line)
            .and_then(|()| SetupGetStringFieldW(&line, 2, Some(&mut buf), None));
        SetupCloseInfFile(inf);
        result?;
    }
    let v = text(&buf);
    ensure!(numbers(&v).is_some(), "invalid DriverVer");
    Ok(v)
}

fn numbers(v: &str) -> Option<[u16; 4]> {
    let mut parts = v.split('.');
    let mut result = [0; 4];
    for n in &mut result {
        *n = parts.next()?.parse().ok()?;
    }
    parts.next().is_none().then_some(result)
}

fn usb_bindings() -> Result<Vec<String>> {
    let class = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(
        r"SYSTEM\CurrentControlSet\Control\Class\{36fc9e60-c465-11cf-8056-444553540000}",
    )?;
    let mut bindings = Vec::new();
    for name in class.enum_keys() {
        let name = name?;
        if name.bytes().all(|b| b.is_ascii_digit()) {
            let key = class.open_subkey(name)?;
            if let Ok(inf) = key.get_value::<String, _>("InfPath") {
                bindings.push(inf.to_ascii_lowercase());
            }
        }
    }
    Ok(bindings)
}

fn protect_usb(drivers: &mut [Driver], bindings: &[String], installed: bool) {
    // The filter is an extension INF without its own devnode. Only let
    // users prune older versions when the bound UDE has a matching filter.
    let current = drivers
        .iter()
        .filter(|d| d.role == Role::Controller && bindings.contains(&d.oem))
        .filter_map(|d| numbers(&d.version))
        .min();
    let paired = current.is_some()
        && drivers
            .iter()
            .any(|d| d.role == Role::Filter && numbers(&d.version) == current);
    for d in drivers {
        d.usage = if bindings.contains(&d.oem) {
            Usage::Bound
        } else if (installed || current.is_some()) && (!paired || numbers(&d.version) >= current) {
            Usage::Protected
        } else {
            Usage::Other
        };
    }
}

fn display_usage(devices: &[DisplayDevice], oem: &str) -> Usage {
    if devices.iter().any(|d| d.inf == oem) {
        Usage::Bound
    } else if devices.iter().any(|d| d.inf.is_empty()) {
        Usage::Protected
    } else {
        Usage::Other
    }
}

fn system_dir() -> Result<PathBuf> {
    let mut buf = [0u16; 512];
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    ensure!((1..buf.len()).contains(&n), "cannot locate System32");
    Ok(PathBuf::from(text(&buf)))
}

pub(super) fn open_device_manager() -> Result<()> {
    let dir = system_dir()?;
    std::process::Command::new(dir.join("mmc.exe"))
        .current_dir(&dir)
        .arg(dir.join("devmgmt.msc"))
        .spawn()?;
    Ok(())
}

pub(super) fn scan(kind: Kind, devices: &[DisplayDevice], installed: bool) -> Result<Vec<Driver>> {
    let roles: &[Role] = match kind {
        Kind::Vdd => &[Role::Display],
        Kind::Usbip => &[Role::Controller, Role::Filter],
        Kind::Conpty => return Ok(Vec::new()),
    };
    let root = system_dir()?.join(r"DriverStore\FileRepository");
    let mut drivers = Vec::new();
    for dir in fs::read_dir(root)? {
        let dir = dir?;
        let name = dir.file_name().to_string_lossy().to_ascii_lowercase();
        let Some(&role) = roles.iter().find(|r| {
            name.strip_prefix(r.file())
                .is_some_and(|s| s.starts_with('_'))
        }) else {
            continue;
        };
        if !dir.file_type()?.is_dir() {
            continue;
        }
        let path = dir.path().join(role.file());
        // Files can remain after Windows has unpublished a package.
        let Ok(oem) = published(&path) else { continue };
        drivers.push(Driver {
            role,
            usage: display_usage(devices, &oem),
            oem,
            version: version(&path)?,
            path,
        });
    }
    if kind == Kind::Usbip && !drivers.is_empty() {
        protect_usb(&mut drivers, &usb_bindings()?, installed);
    }
    drivers.sort_by_key(|d| (std::cmp::Reverse(numbers(&d.version)), d.oem.clone()));
    Ok(drivers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::install::{Change, Inventory, Local};

    #[test]
    fn vdd_cleanup_does_not_require_the_service_but_rebinding_does() {
        let mut driver = Driver {
            role: Role::Display,
            oem: "oem2.inf".into(),
            version: "26.12.3.88".into(),
            usage: Usage::Other,
            path: PathBuf::new(),
        };
        let mut inventory = Inventory {
            local: Local::Installed("26.12.3.103".into()),
            drivers: vec![driver.clone()],
            ..Inventory::default()
        };
        for service in [false, true] {
            inventory.vdd_service = service;
            assert_eq!(inventory.can_install(Kind::Vdd), service);
            assert!(inventory.can_install(Kind::Usbip));
            assert!(inventory.can_install(Kind::Conpty));
            assert!(inventory.permits(Kind::Vdd, &Change::Remove));
            for usage in [Usage::Other, Usage::Bound] {
                driver.usage = usage;
                inventory.drivers[0] = driver.clone();
                assert_eq!(
                    inventory.permits(Kind::Vdd, &Change::Bind(driver.clone())),
                    service
                );
                assert_eq!(
                    inventory.permits(Kind::Vdd, &Change::Delete(driver.clone())),
                    usage == Usage::Other
                );
            }
        }
    }

    #[test]
    fn protects_bound_controller_and_paired_filter_not_older_copies() {
        let driver = |oem: &str, role, version: &str| Driver {
            role,
            version: version.into(),
            oem: oem.into(),
            usage: Usage::Other,
            path: PathBuf::new(),
        };
        let mut drivers = [
            driver("oem1.inf", Role::Controller, "12.1.9.400"),
            driver("oem2.inf", Role::Filter, "12.1.9.400"),
            driver("oem3.inf", Role::Controller, "12.1.30.403"),
            driver("oem4.inf", Role::Filter, "12.1.30.403"),
        ];
        let bound = ["oem3.inf".into()];
        protect_usb(&mut drivers, &[], true);
        assert!(drivers.iter().all(|d| d.usage == Usage::Protected));
        protect_usb(&mut drivers[..3], &bound, true);
        assert!(drivers[..3].iter().all(|d| d.usage != Usage::Other));
        protect_usb(&mut drivers, &bound, true);
        assert_eq!(
            drivers.map(|d| d.usage),
            [Usage::Other, Usage::Other, Usage::Bound, Usage::Protected]
        );
    }

    #[test]
    fn display_packages_are_identified_by_inf_not_just_version() {
        let mut devices = [DisplayDevice {
            instance: "our display".into(),
            version: "26.12.3.103".into(),
            inf: "oem3.inf".into(),
            owned: true,
        }];
        assert_eq!(display_usage(&devices, "oem3.inf"), Usage::Bound);
        assert_eq!(display_usage(&devices, "oem32.inf"), Usage::Other);
        devices[0].inf.clear();
        assert_eq!(display_usage(&devices, "oem32.inf"), Usage::Protected);
    }

    #[test]
    #[ignore = "read-only inventory of this Windows machine"]
    fn list_published_drivers() -> Result<()> {
        for kind in [Kind::Vdd, Kind::Usbip] {
            println!("{kind:?}: {:?}", scan(kind, &[], true)?);
        }
        Ok(())
    }
}
