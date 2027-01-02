//! Windows component operations. No arbitrary installer path, command line
//! or extraction destination can be supplied to an elevated Airhand helper.
use super::{
    Kind,
    drivers::{self, Driver, Usage},
};
use airhand_host::{runtime::virtual_display as vdd, windows_components as pty, winsvc};
use airhand_updater::{
    components::{Package, packages},
    normalize_proxy,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    cmp::Ordering,
    fs::{self, File},
    hash::{DefaultHasher, Hash, Hasher},
    io::{Cursor, Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, ERROR_CANCELLED, GetLastError, WAIT_OBJECT_0},
        System::{
            Com::{
                COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
            },
            SystemInformation::{IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_AMD64},
            Threading::{
                CreateMutexW, GetCurrentProcess, GetExitCodeProcess, INFINITE, IsWow64Process2,
                WaitForSingleObject,
            },
        },
        UI::{
            Shell::{
                SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
            },
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    },
    core::{HSTRING, Owned, PCWSTR, w},
};
use winreg::{
    RegKey,
    enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY},
};
use zip::ZipArchive;

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum Local {
    Absent,
    Installed(String),
    ConflictingUsb(Vec<UsbRegistration>),
    Damaged,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Inventory {
    pub local: Local,
    pub displays: Vec<vdd::DisplayDevice>,
    pub vdd_service: bool,
    pub vdd_in_use: bool,
    pub drivers: Vec<Driver>,
    pub store_error: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Change {
    Install(Package),
    Remove,
    Bind(Driver),
    Delete(Driver),
}

impl Inventory {
    pub fn version(&self) -> Option<&str> {
        match &self.local {
            Local::Installed(version) => Some(version),
            _ => None,
        }
    }

    pub fn foreign(&self) -> bool {
        self.displays.iter().any(|d| !d.owned)
    }

    // A portable copy can clean up an old installation but cannot run
    // the service that enables the display for a session.
    pub fn can_install(&self, kind: Kind) -> bool {
        kind != Kind::Vdd || self.vdd_service
    }

    pub fn permits(&self, kind: Kind, change: &Change) -> bool {
        if self.foreign()
            || self.vdd_in_use
            || matches!(self.local, Local::Unknown | Local::ConflictingUsb(_))
        {
            return false;
        }
        match change {
            Change::Install(pkg) => self.can_install(kind) && pkg.kind() == kind,
            Change::Remove => matches!(self.local, Local::Installed(_) | Local::Damaged),
            Change::Bind(d) => kind == Kind::Vdd && self.vdd_service && self.drivers.contains(d),
            Change::Delete(d) => d.usage == Usage::Other && self.drivers.contains(d),
        }
    }

    // Detect changes during the UAC prompt, not an authorization token.
    // The helper still resolves and validates every package independently.
    fn stamp(&self) -> String {
        let mut hash = DefaultHasher::new();
        self.hash(&mut hash);
        format!("{:016x}", hash.finish())
    }
}

const USB_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{199505b0-b93d-4521-a8c7-897818e0205a}_is1";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct UsbRegistration {
    pub version: String,
    pub location: String,
    uninstall: String,
}

// USBip has one machine-wide Inno AppId. Its uninstaller removes *all*
// UDE/filter packages, so conflicting views aren't independently removable
// installs. Never silently pick the first one for an elevated operation.
fn usb_registrations() -> Result<Vec<UsbRegistration>> {
    let mut found = Vec::new();
    for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
        match RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(USB_KEY, KEY_READ | view) {
            Ok(key) => found.push(UsbRegistration {
                version: key.get_value("DisplayVersion").unwrap_or_default(),
                location: key.get_value("InstallLocation").unwrap_or_default(),
                uninstall: key.get_value("UninstallString").unwrap_or_default(),
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    found.dedup();
    Ok(found)
}

pub(crate) fn conpty_dir() -> Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name("conpty"))
}

pub(super) fn probe(kind: Kind) -> Result<Inventory> {
    let mut inventory = Inventory::default();
    inventory.local = match kind {
        Kind::Vdd => {
            // Recheck on refresh, before UAC and in the helper. A service
            // registered to a different copy of Airhand doesn't qualify.
            inventory.vdd_service = winsvc::installed_here();
            inventory.displays = vdd::devices()?;
            inventory.vdd_in_use = vdd::recorded() && vdd::in_use()?;
            match inventory.displays.iter().find(|d| d.owned) {
                Some(d) if !d.version.is_empty() => Local::Installed(d.version.clone()),
                Some(_) => Local::Damaged,
                None if vdd::recorded() => Local::Damaged,
                None => Local::Absent,
            }
        }
        Kind::Usbip => {
            let registrations = usb_registrations()?;
            match registrations.as_slice() {
                [] => Local::Absent,
                [app] => Local::Installed(app.version.clone()),
                _ => Local::ConflictingUsb(registrations),
            }
        }
        Kind::Conpty => match pty::conpty_version(&conpty_dir()?) {
            Ok(Some(v)) => Local::Installed(v),
            Ok(None) => Local::Absent,
            Err(e) => {
                tracing::warn!("ConPTY: {e:#}");
                Local::Damaged
            }
        },
    };
    match drivers::scan(kind, &inventory.displays, inventory.local != Local::Absent) {
        Ok(drivers) => inventory.drivers = drivers,
        Err(e) => {
            tracing::warn!("cannot list {kind:?} driver packages: {e:#}");
            inventory.store_error = true;
        }
    }
    Ok(inventory)
}

pub(super) fn supported(kind: Kind) -> bool {
    if kind == Kind::Conpty {
        return true;
    }
    let (mut process, mut native) = (IMAGE_FILE_MACHINE::default(), IMAGE_FILE_MACHINE::default());
    if unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, Some(&mut native)) }.is_err()
        || native != IMAGE_FILE_MACHINE_AMD64
    {
        return false;
    }
    if kind == Kind::Usbip {
        let build = RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
            .and_then(|k| k.get_value::<String, _>("CurrentBuildNumber"))
            .ok()
            .and_then(|s| s.parse::<u32>().ok());
        return build.is_some_and(|b| b >= 18362);
    }
    true
}

#[derive(Debug)]
struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}
impl std::error::Error for Cancelled {}

pub(super) fn cancelled(e: &anyhow::Error) -> bool {
    e.is::<Cancelled>()
}

fn elevate(exe: &Path, args: &str) -> Result<()> {
    let path = HSTRING::from(exe);
    let args = HSTRING::from(args);
    let dir = HSTRING::from(exe.parent().context("no parent directory")?);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(path.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        lpDirectory: PCWSTR(dir.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: strings live through the synchronous call. The shell returns
    // an owned process handle; never assume accepting the UAC prompt = success.
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let started = ShellExecuteExW(&mut info);
        if com.is_ok() {
            CoUninitialize()
        }
        if let Err(e) = started {
            if e.code() == ERROR_CANCELLED.to_hresult() {
                return Err(Cancelled.into());
            }
            return Err(e.into());
        }
        ensure!(!info.hProcess.is_invalid(), "missing installer process");
        let handle = Owned::new(info.hProcess);
        ensure!(
            WaitForSingleObject(*handle, INFINITE) == WAIT_OBJECT_0,
            "installer wait failed"
        );
        let mut code = 0;
        GetExitCodeProcess(*handle, &mut code)?;
        match code {
            0 => Ok(()),
            2 | 5 | 1223 => Err(Cancelled.into()),
            _ => bail!("installer exited with {code}"),
        }
    }
}

fn uninstaller(value: &str, location: &str) -> Result<PathBuf> {
    let file = PathBuf::from(value.trim_matches('"'));
    let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let number = name
        .strip_prefix("unins")
        .and_then(|n| n.strip_suffix(".exe"))
        .unwrap_or("");
    ensure!(
        number.len() == 3
            && number.bytes().all(|c| c.is_ascii_digit())
            && file.is_absolute()
            && file.parent() == Some(Path::new(location.trim_matches('"'))),
        "unexpected USBip uninstall registration"
    );
    Ok(file)
}

fn remove_usb() -> Result<()> {
    let registrations = usb_registrations()?;
    let app = match registrations.as_slice() {
        [] => return Ok(()),
        [app] => app,
        _ => bail!("conflicting USBip installations"),
    };
    let path = uninstaller(&app.uninstall, &app.location)?;
    airhand_paths::machine::check_program_file(&path)?;
    elevate(&path, "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART")?;
    ensure!(usb_registrations()?.is_empty(), "USBip is still registered");
    Ok(())
}

// Only extract these fixed leaves into fresh folders; no archive-provided
// path, link, mode or executable outside the allowlist is ever materialized.
fn unpack(data: &[u8], names: [&str; 3]) -> Result<[Vec<u8>; 3]> {
    const MAX: u64 = 16 << 20;
    let mut zip = ZipArchive::new(Cursor::new(data))?;
    let mut files = [const { Vec::new() }; 3];
    for (name, bytes) in names.into_iter().zip(&mut files) {
        let file = zip.by_name(name)?;
        let size = file.size();
        ensure!(
            file.is_file() && !file.is_symlink() && (1..=MAX).contains(&size),
            "invalid archive entry"
        );
        file.take(size + 1).read_to_end(bytes)?;
        ensure!(bytes.len() as u64 == size, "truncated component");
    }
    Ok(files)
}

fn write_files(dir: &Path, names: [&str; 3], contents: &[Vec<u8>; 3]) -> Result<()> {
    for (name, bytes) in names.into_iter().zip(contents) {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        File::create_new(path)?.write_all(bytes)?;
    }
    Ok(())
}

const VDD_FILES: [&str; 3] = ["MttVDD.inf", "MttVDD.cat", "MttVDD.dll"];

fn prepare_vdd(dir: &Path, version: &str, data: &[u8]) -> Result<PathBuf> {
    let source = if version == "25.7.23" {
        [
            "VirtualDisplayDriver/MttVDD.inf",
            "VirtualDisplayDriver/mttvdd.cat",
            "VirtualDisplayDriver/MttVDD.dll",
        ]
    } else {
        VDD_FILES
    };
    write_files(dir, VDD_FILES, &unpack(data, source)?)?;
    check_vdd(dir, version)
}

fn check_vdd(dir: &Path, version: &str) -> Result<PathBuf> {
    pty::verify_publisher(&dir.join(VDD_FILES[1]), "SignPath Foundation")?;
    let inf = dir.join(VDD_FILES[0]);
    ensure!(
        Kind::Vdd.compare(version, &drivers::version(&inf)?) == Some(Ordering::Equal),
        "unexpected VDD build"
    );
    Ok(inf)
}

fn bind_vdd(inf: &Path) -> Result<()> {
    let build = drivers::version(inf)?;
    match vdd::install(inf)? {
        vdd::Installed::Done => (),
        vdd::Installed::Declined => return Err(Cancelled.into()),
        vdd::Installed::Foreign => bail!("another application owns MttVDD"),
    }
    ensure!(
        vdd::devices()?
            .iter()
            .any(|d| d.owned && d.version == build),
        "unexpected installed VDD build"
    );
    Ok(())
}

fn vdd_work_dir() -> Result<tempfile::TempDir> {
    // This root has an admin-only DACL.
    Ok(tempfile::tempdir_in(
        airhand_paths::machine::ensure_virtual_display_dir()?,
    )?)
}

fn install_usb(data: &[u8]) -> Result<()> {
    let work = tempfile::tempdir()?;
    let path = work.path().join("USBip-setup.exe");
    File::create_new(&path)?.write_all(data)?;
    // Block replacement from verification until the installer exits.
    let _lock = File::options().read(true).share_mode(1).open(&path)?;
    pty::verify_publisher(&path, "Cloudyne Systems (Scheibling Consulting AB)")?;
    elevate(
        &path,
        "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /COMPONENTS=main,client",
    )
}

fn prepare_conpty(dir: &Path, version: &str, data: &[u8]) -> Result<()> {
    let files = unpack(
        data,
        [
            "runtimes/win-x64/native/conpty.dll",
            "build/native/runtimes/x64/OpenConsole.exe",
            "build/native/runtimes/arm64/OpenConsole.exe",
        ],
    )?;
    write_files(dir, pty::FILES, &files)?;
    let manifest = pty::Conpty::new(version, &files);
    fs::write(dir.join(pty::MANIFEST), serde_json::to_vec(&manifest)?)?;
    fs::write(
        dir.join("LICENSE.txt"),
        include_bytes!("../../../packaging/windows/conpty/LICENSE.txt"),
    )?;
    ensure!(
        pty::conpty_version(dir)?.as_deref() == Some(version),
        "ConPTY verification failed"
    );
    Ok(())
}

/// Move only known component files. Never recursively delete an existing
/// directory; unexpected files, locked terminals and failed swaps are safe.
fn replace_conpty(dir: &Path, package: Option<(&str, &[u8])>) -> Result<()> {
    let present = pty::ordinary(dir, true)?;
    if !present && package.is_none() {
        return Ok(());
    }
    let work = tempfile::tempdir_in(dir.parent().context("missing install root")?)?;
    let new = work.path().join("new");
    if let Some((version, bytes)) = package {
        prepare_conpty(&new, version, bytes)?;
    }
    let backup = work.path().join("backup");
    let mut moved = Vec::new();
    let result = (|| -> Result<()> {
        if present {
            for sub in ["x64", "arm64"] {
                pty::ordinary(&dir.join(sub), true)?;
            }
            for name in pty::FILES.into_iter().chain([pty::MANIFEST, "LICENSE.txt"]) {
                if pty::ordinary(&dir.join(name), false)? {
                    let saved = backup.join(name);
                    fs::create_dir_all(saved.parent().unwrap())?;
                    fs::rename(dir.join(name), &saved)?;
                    moved.push(name);
                }
            }
            for sub in ["x64", "arm64"] {
                if dir.join(sub).try_exists()? {
                    fs::remove_dir(dir.join(sub))?;
                }
            }
            fs::remove_dir(dir)?;
        }
        if package.is_some() {
            fs::rename(new, dir)?;
        }
        Ok(())
    })();
    if result.is_err() && !moved.is_empty() {
        let work = work.keep();
        for name in moved.into_iter().rev() {
            let dest = dir.join(name);
            fs::create_dir_all(dest.parent().unwrap())?;
            fs::rename(backup.join(name), dest)?;
        }
        fs::remove_dir_all(work)?;
    }
    result
}

fn perform(kind: Kind, expected: &Inventory, change: &Change, proxy: &str) -> Result<()> {
    ensure!(
        supported(kind) && expected.permits(kind, change),
        "unsupported change"
    );
    match change {
        Change::Install(pkg) => {
            let data = pkg.download(proxy).map_err(anyhow::Error::msg)?;
            ensure!(
                probe(kind)? == *expected,
                "component changed during download"
            );
            match kind {
                Kind::Vdd => {
                    let work = vdd_work_dir()?;
                    bind_vdd(&prepare_vdd(work.path(), pkg.version(), &data)?)
                }
                Kind::Usbip => install_usb(&data),
                Kind::Conpty => replace_conpty(&conpty_dir()?, Some((pkg.version(), &data))),
            }
        }
        Change::Remove => match kind {
            Kind::Usbip => remove_usb(),
            Kind::Conpty => replace_conpty(&conpty_dir()?, None),
            Kind::Vdd => vdd::uninstall(),
        },
        Change::Bind(driver) => {
            // UpdateDriverForPlugAndPlayDevices expects a distribution
            // directory, not the system INF or the FileRepository itself.
            let work = vdd_work_dir()?;
            let source = driver.vdd_directory()?;
            for leaf in VDD_FILES {
                let path = source.join(leaf);
                ensure!(pty::ordinary(&path, false)?, "missing VDD file");
                fs::copy(path, work.path().join(leaf))?;
            }
            bind_vdd(&check_vdd(work.path(), &driver.version)?)
        }
        Change::Delete(driver) => driver.remove(),
    }
}

fn helper_args(kind: Kind, expected: &Inventory, change: &Change, proxy: &str) -> Result<String> {
    let name = match kind {
        Kind::Vdd => "vdd",
        Kind::Usbip => "usbip",
        Kind::Conpty => "conpty",
    };
    let target = format!("{name} {}", expected.stamp());
    Ok(match change {
        Change::Install(pkg) => {
            let proxy = normalize_proxy(proxy).context("invalid proxy")?;
            format!(
                "--install-component {target} {} {} {proxy}",
                pkg.version(),
                pkg.digest()
            )
        }
        Change::Remove => format!("--remove-component {target}"),
        Change::Bind(d) => format!("--bind-driver {target} {}", d.oem),
        Change::Delete(d) => format!("--remove-driver {target} {}", d.oem),
    })
}

pub(super) fn apply(kind: Kind, expected: Inventory, change: Change, proxy: &str) -> Result<()> {
    // Same lifetime-based lock as setup/uninstall. The parent holds it
    // through UAC and waits for the child; helpers do not acquire it again.
    let _transaction = unsafe {
        let handle = Owned::new(CreateMutexW(None, false, w!("Global\\Airhand.Install"))?);
        ensure!(
            GetLastError() != ERROR_ALREADY_EXISTS,
            "another installer is active"
        );
        handle
    };
    ensure!(
        supported(kind) && expected.permits(kind, &change) && probe(kind)? == expected,
        "component state changed"
    );
    let machine = winsvc::installed_here();
    if kind == Kind::Vdd || (kind == Kind::Conpty && machine) || matches!(change, Change::Delete(_))
    {
        // Only the single operation runs elevated, never the GUI/host.
        let exe = std::env::current_exe()?;
        if machine {
            airhand_paths::machine::check_program_file(&exe)?;
        }
        let _lock = File::options().read(true).share_mode(1).open(&exe)?;
        elevate(&exe, &helper_args(kind, &expected, &change, proxy)?)?;
    } else {
        perform(kind, &expected, &change, proxy)?;
    }
    let after = probe(kind)?;
    let confirmed = match change {
        Change::Install(pkg) => matches!(after.local, Local::Installed(ref v)
            if kind.compare(pkg.version(), v) == Some(Ordering::Equal)),
        Change::Remove => after.local == Local::Absent,
        Change::Bind(d) => after
            .displays
            .iter()
            .any(|dev| dev.owned && dev.inf == d.oem && dev.version == d.version),
        Change::Delete(d) => {
            !after.store_error && !after.drivers.iter().any(|other| other.oem == d.oem)
        }
    };
    ensure!(confirmed, "component change could not be confirmed");
    Ok(())
}

// Check the requested operation before looking up any download. A UAC
// grant alone is not sufficient to install a driver for a portable copy.
fn helper_kind(command: &str, name: &str, machine: bool) -> Result<Kind> {
    match (name, command) {
        ("vdd", "--remove-component" | "--remove-driver") => Ok(Kind::Vdd),
        ("vdd", "--install-component" | "--bind-driver") if machine => Ok(Kind::Vdd),
        ("conpty", "--install-component" | "--remove-component") if machine => Ok(Kind::Conpty),
        ("usbip", "--remove-driver") => Ok(Kind::Usbip),
        _ => bail!("unsupported elevated component operation"),
    }
}

fn machine_change(args: &[String]) -> Result<()> {
    let [command, name, stamp, rest @ ..] = args else {
        bail!("invalid component request")
    };
    let machine = winsvc::installed_here();
    let kind = helper_kind(command, name, machine)?;
    if machine {
        airhand_paths::machine::check_program_file(&std::env::current_exe()?)?;
    }
    let expected = probe(kind)?;
    ensure!(
        &expected.stamp() == stamp,
        "component changed during elevation"
    );
    let proxy = rest.get(2).map(String::as_str).unwrap_or("");
    // Re-resolve after elevation. An unprivileged caller cannot authorize
    // arbitrary bytes or paths with a digest or a published name.
    let change = match (command.as_str(), rest) {
        ("--install-component", [version, digest] | [version, digest, _]) => {
            let pkg = packages(kind, proxy, expected.version())
                .map_err(anyhow::Error::msg)?
                .into_iter()
                .find(|p| p.version() == version && p.digest() == *digest)
                .context("release changed; please check again")?;
            Change::Install(pkg)
        }
        ("--remove-component", []) => Change::Remove,
        ("--bind-driver" | "--remove-driver", [oem]) => {
            let d = expected
                .drivers
                .iter()
                .find(|d| d.oem == *oem)
                .context("unknown driver")?;
            if command == "--bind-driver" {
                Change::Bind(d.clone())
            } else {
                Change::Delete(d.clone())
            }
        }
        _ => bail!("invalid component request"),
    };
    perform(kind, &expected, &change, proxy)
}

pub(super) fn command() -> Option<i32> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let result = match args.first()?.as_str() {
        "--install-component" | "--remove-component" | "--bind-driver" | "--remove-driver" => {
            machine_change(&args)
        }
        "--uninstall-usbip" if args.len() == 1 => remove_usb(),
        "--uninstall-conpty" if args.len() == 1 => {
            conpty_dir().and_then(|dir| replace_conpty(&dir, None))
        }
        _ => return None,
    };
    Some(match result {
        Ok(()) => 0,
        Err(e) if cancelled(&e) => 2,
        Err(e) => {
            eprintln!("component: {e:#}");
            1
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elevated_vdd_install_and_local_binding_require_the_registered_executable() {
        for command in ["--install-component", "--bind-driver"] {
            assert!(helper_kind(command, "vdd", false).is_err());
            assert_eq!(helper_kind(command, "vdd", true).unwrap(), Kind::Vdd);
        }
        for command in ["--remove-component", "--remove-driver"] {
            assert_eq!(helper_kind(command, "vdd", false).unwrap(), Kind::Vdd);
            assert_eq!(helper_kind(command, "vdd", true).unwrap(), Kind::Vdd);
        }
        assert!(helper_kind("--remove-component", "conpty", false).is_err());
        assert!(helper_kind("--remove-driver", "usbip", false).is_ok());
    }

    #[test]
    fn a_second_display_or_active_session_blocks_modifying_our_device() {
        let mut inventory = Inventory {
            local: Local::Installed("26.12.3.103".into()),
            displays: vec![vdd::DisplayDevice {
                instance: "Airhand".into(),
                version: "26.12.3.103".into(),
                inf: "oem17.inf".into(),
                owned: true,
            }],
            ..Inventory::default()
        };
        let before = inventory.stamp();
        assert!(inventory.permits(Kind::Vdd, &Change::Remove));
        inventory.vdd_in_use = true;
        assert!(!inventory.permits(Kind::Vdd, &Change::Remove));
        assert_ne!(before, inventory.stamp());
        inventory.vdd_in_use = false;
        inventory.displays.push(vdd::DisplayDevice {
            instance: "Another app".into(),
            version: "26.12.3.88".into(),
            inf: "oem18.inf".into(),
            owned: false,
        });
        assert_eq!(inventory.version(), Some("26.12.3.103"));
        assert_ne!(before, inventory.stamp());
        assert!(!inventory.permits(Kind::Vdd, &Change::Remove));
    }

    #[test]
    fn unavailable_or_unknown_is_not_uninstallable() {
        for local in [Local::Absent, Local::Unknown] {
            let inventory = Inventory {
                local,
                ..Inventory::default()
            };
            assert!(!inventory.permits(Kind::Conpty, &Change::Remove));
        }
        let damaged = Inventory {
            local: Local::Damaged,
            ..Inventory::default()
        };
        assert!(damaged.permits(Kind::Conpty, &Change::Remove));
    }

    #[test]
    fn mismatched_usb_registrations_never_choose_an_uninstaller_by_order() {
        let apps = ["0.9.8.0", "0.9.8.1"].map(|v| UsbRegistration {
            version: v.into(),
            location: format!(r"C:\Program Files\USBip-{v}"),
            uninstall: format!(r"C:\Program Files\USBip-{v}\unins000.exe"),
        });
        let inventory = Inventory {
            local: Local::ConflictingUsb(apps.into()),
            ..Inventory::default()
        };
        assert!(!inventory.permits(Kind::Usbip, &Change::Remove));
    }

    #[test]
    fn registration_is_not_an_arbitrary_shell_command() {
        let root = r"C:\Program Files\USBip\";
        let exe = r"C:\Program Files\USBip\unins000.exe";
        assert_eq!(
            uninstaller(&format!("\"{exe}\""), root).unwrap(),
            Path::new(exe)
        );
        for bad in [
            "unins000.exe",
            r"C:\Elsewhere\unins000.exe",
            r"C:\Program Files\USBip\run.exe",
            r#""C:\Program Files\USBip\unins000.exe" /other"#,
        ] {
            assert!(uninstaller(bad, root).is_err());
        }
    }

    #[test]
    fn failed_staging_or_unknown_files_leave_the_old_package_intact() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("conpty");
        fs::create_dir_all(&dir).unwrap();
        let old = dir.join("conpty.dll");
        fs::write(&old, b"old").unwrap();
        assert!(replace_conpty(&dir, Some(("1.2.3", b"not a zip"))).is_err());
        assert_eq!(fs::read(&old).unwrap(), b"old");
        let other = dir.join("unrelated");
        fs::write(&other, b"preserve").unwrap();
        assert!(replace_conpty(&dir, None).is_err());
        assert_eq!(fs::read(&old).unwrap(), b"old");
        assert_eq!(fs::read(&other).unwrap(), b"preserve");
        fs::remove_file(other).unwrap();
        replace_conpty(&dir, None).unwrap();
        assert!(!dir.exists());
        replace_conpty(&dir, None).unwrap();
    }

    #[test]
    fn never_load_a_forged_manifest_or_shadow_console() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let data = [b"fake".to_vec(), b"fake".to_vec(), b"fake".to_vec()];
        write_files(dir, pty::FILES, &data).unwrap();
        let manifest = pty::Conpty::new("1.25.100", &data);
        fs::write(
            dir.join(pty::MANIFEST),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        assert!(pty::conpty_version(dir).is_err());
        fs::write(dir.join("OpenConsole.exe"), b"shadow").unwrap();
        assert!(pty::conpty_version(dir).is_err());
    }

    #[test]
    #[ignore = "GitHub and Windows trust store; temporary files only, no drivers or programs are run"]
    fn verify_official_packages_without_installing() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        for kind in Kind::ALL {
            for pkg in packages(kind, "", None).map_err(anyhow::Error::msg)? {
                let work = tempfile::tempdir_in(tmp.path())?;
                let data = pkg.download("").map_err(anyhow::Error::msg)?;
                println!("Checking {:?} {}", kind, pkg.version());
                match kind {
                    Kind::Vdd => {
                        prepare_vdd(work.path(), pkg.version(), &data)?;
                    }
                    Kind::Usbip => {
                        let file = work.path().join("setup.exe");
                        fs::write(&file, &data)?;
                        pty::verify_publisher(
                            &file,
                            "Cloudyne Systems (Scheibling Consulting AB)",
                        )?;
                        assert!(pty::verify_publisher(&file, "Microsoft Corporation").is_err());
                    }
                    Kind::Conpty => {
                        let dir = work.path().join("conpty");
                        for _ in 0..2 {
                            replace_conpty(&dir, Some((pkg.version(), &data)))?;
                            assert_eq!(pty::conpty_version(&dir)?.as_deref(), Some(pkg.version()));
                        }
                        fs::write(dir.join(pty::FILES[0]), b"tampered")?;
                        assert!(pty::conpty_version(&dir).is_err());
                        replace_conpty(&dir, None)?;
                        assert_eq!(pty::conpty_version(&dir)?, None);
                    }
                }
            }
        }
        Ok(())
    }
}
