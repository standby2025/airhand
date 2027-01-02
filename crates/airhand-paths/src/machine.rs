//! Windows data roots and the trust boundary for files used by LocalSystem.
//! Also included directly by the standalone installer; keep this std-only.

use std::ffi::{OsString, c_void};
use std::fs::{self, File};
use std::io::{Error, ErrorKind, Result};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::{ptr, slice};

pub(crate) const HOST_FILES: [&str; 2] = ["config.toml", "privacy.png"];

// Protected *at creation*, including the owner. A desktop running as an
// ordinary user can read metadata/configuration but cannot change it.
const HOST_SDDL: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FRFX;;;BU)";
// LocalService (the display driver) must be able to read the XML.
const DISPLAY_SDDL: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FRFX;;;WD)";

type Ptr = *mut c_void;

#[repr(C)]
struct SecurityAttributes {
    length: u32,
    descriptor: Ptr,
    inherit: i32,
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn SHGetFolderPathW(hwnd: Ptr, folder: i32, token: Ptr, flags: u32, path: *mut u16) -> i32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn GetSecurityInfo(
        handle: Ptr,
        kind: u32,
        info: u32,
        owner: *mut Ptr,
        group: *mut Ptr,
        dacl: *mut Ptr,
        sacl: *mut Ptr,
        descriptor: *mut Ptr,
    ) -> u32;
    fn ConvertSidToStringSidW(sid: Ptr, result: *mut *mut u16) -> i32;
    fn GetAce(acl: Ptr, index: u32, ace: *mut Ptr) -> i32;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        sddl: *const u16,
        revision: u32,
        descriptor: *mut Ptr,
        size: *mut u32,
    ) -> i32;
    #[cfg(test)]
    fn GetSecurityDescriptorDacl(
        sd: Ptr,
        present: *mut i32,
        acl: *mut Ptr,
        default: *mut i32,
    ) -> i32;
    #[cfg(test)]
    fn GetSecurityDescriptorOwner(sd: Ptr, owner: *mut Ptr, default: *mut i32) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LocalFree(mem: Ptr) -> Ptr;
    fn CreateDirectoryW(path: *const u16, security: *const SecurityAttributes) -> i32;
}

pub(crate) fn folder(id: i32) -> Result<PathBuf> {
    let mut text = [0; 260];
    // SAFETY: SHGetFolderPathW takes a MAX_PATH output buffer. Request the
    // current shell location, not a default, environment variable or CSIDL_FLAG_CREATE.
    let hr =
        unsafe { SHGetFolderPathW(ptr::null_mut(), id, ptr::null_mut(), 0, text.as_mut_ptr()) };
    if hr != 0 {
        return Err(Error::other("cannot locate a Windows known folder"));
    }
    let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
    let path = PathBuf::from(OsString::from_wide(&text[..end]));
    if !path.is_absolute() {
        return Err(Error::other("invalid Windows known folder"));
    }
    Ok(path)
}

pub(crate) fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .map(|c| {
            if c == u16::from(b'/') {
                u16::from(b'\\')
            } else {
                c
            }
        })
        .chain([0])
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Protection {
    // ProgramData and a pre-existing Airhand parent made by the display
    // driver can allow creating *siblings*, but never replacing our child.
    Parent,
    Host,
    #[allow(dead_code)] // Used by the standalone installer.
    Program,
}

unsafe fn trusted(sid: Ptr, policy: Protection, inherit_only: bool) -> bool {
    let mut text = ptr::null_mut();
    // SAFETY: sid is from the OS-owned security descriptor below.
    unsafe {
        if ConvertSidToStringSidW(sid, &mut text) == 0 {
            return false;
        }
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        let sid = String::from_utf16_lossy(slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        match sid.as_str() {
            "S-1-5-18" | "S-1-5-32-544" => true, // SYSTEM, Administrators
            "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464" => {
                policy != Protection::Host // TrustedInstaller
            }
            "S-1-3-0" => policy != Protection::Host && inherit_only, // CREATOR OWNER
            _ => false,
        }
    }
}

unsafe fn protected(owner: Ptr, acl: Ptr, policy: Protection) -> bool {
    // Generic write/all, delete, change owner/DACL and FILE_DELETE_CHILD.
    // Only the protected leaf and Program Files also forbid adding files
    // and directories and writing data, attributes or extended attributes.
    let forbidden = if policy == Protection::Parent {
        0x500d_0040
    } else {
        0x500d_0156
    };
    // SAFETY: ACL and ACE pointers remain valid until the descriptor is freed.
    // ACL.AceCount is WORD 2. An ACCESS_ALLOWED_ACE has a four-byte header,
    // four-byte mask and a variable-length SID starting at byte 8.
    unsafe {
        if acl.is_null() || owner.is_null() || !trusted(owner, policy, false) {
            return false;
        }
        let count = *acl.cast::<u16>().add(2);
        for i in 0..u32::from(count) {
            let mut ace = ptr::null_mut();
            if GetAce(acl, i, &mut ace) == 0 {
                return false;
            }
            let bytes = ace.cast::<u8>();
            match *bytes {
                1 => continue, // ACCESS_DENIED_ACE_TYPE
                0 => {
                    let mask = *bytes.cast::<u32>().add(1);
                    let inherit_only = *bytes.add(1) & 8 != 0;
                    if policy == Protection::Parent && inherit_only {
                        continue; // Each child is checked independently.
                    }
                    if mask & forbidden != 0 && !trusted(bytes.add(8).cast(), policy, inherit_only)
                    {
                        return false;
                    }
                }
                _ => return false, // fail closed on nonstandard ACEs
            }
        }
        true
    }
}

fn check_acl(file: &File, path: &Path, policy: Protection) -> Result<()> {
    let (mut owner, mut acl, mut descriptor) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    // SAFETY: request owner + DACL of this open file. The returned descriptor
    // owns both pointers; free it once after examining the ACL.
    unsafe {
        let status = GetSecurityInfo(
            file.as_raw_handle(),
            1,
            5,
            &mut owner,
            ptr::null_mut(),
            &mut acl,
            ptr::null_mut(),
            &mut descriptor,
        );
        if status != 0 {
            return Err(Error::from_raw_os_error(status as i32));
        }
        let secure = protected(owner, acl, policy);
        LocalFree(descriptor);
        if !secure {
            return Err(Error::other(format!(
                "unsafe permissions: {}",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Inspect the reparse flag, type, owner and DACL on the *same* object.
pub(crate) fn check_entry(
    path: &Path,
    policy: Option<Protection>,
    directory: bool,
) -> Result<bool> {
    Ok(open_entry(path, policy, directory, false)?.is_some())
}

fn open_entry(
    path: &Path,
    policy: Option<Protection>,
    directory: bool,
    bind_parent: bool,
) -> Result<Option<File>> {
    let mut open = File::options();
    let mut access = 0x80; // FILE_READ_ATTRIBUTES
    if policy.is_some() {
        access |= 0x20000; // READ_CONTROL
    }
    if bind_parent {
        // Keep the shared Airhand parent stable while binding its child.
        // A metadata-only handle does not participate in share checks.
        access |= 1; // FILE_LIST_DIRECTORY
        open.share_mode(1); // FILE_SHARE_READ
    }
    open.access_mode(access).custom_flags(0x0220_0000); // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
    let file = match open.open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let info = file.metadata()?;
    if info.file_attributes() & 0x400 != 0 || info.is_dir() != directory {
        return Err(Error::other(format!("unsafe path: {}", path.display())));
    }
    if let Some(policy) = policy {
        check_acl(&file, path, policy)?;
    }
    Ok(Some(file))
}

fn create_protected(path: &Path, sddl: &str) -> Result<()> {
    let text: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
    let mut attributes = SecurityAttributes {
        length: size_of::<SecurityAttributes>() as u32,
        descriptor: ptr::null_mut(),
        inherit: 0,
    };
    // SAFETY: both strings are NUL terminated; the converted descriptor
    // remains live for CreateDirectoryW. Never rewrite an existing ACL.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            1,
            &mut attributes.descriptor,
            ptr::null_mut(),
        ) == 0
        {
            return Err(Error::last_os_error());
        }
        let created = CreateDirectoryW(wide(path).as_ptr(), &attributes);
        let error = Error::last_os_error();
        LocalFree(attributes.descriptor);
        if created == 0 && error.kind() != ErrorKind::AlreadyExists {
            return Err(error);
        }
    }
    Ok(())
}

fn directory(path: &Path, policy: Option<Protection>, create: bool) -> Result<Option<File>> {
    let open = || open_entry(path, policy, true, policy == Some(Protection::Parent));
    let existing = open()?;
    if !create || existing.is_some() {
        return Ok(existing);
    }
    if policy.is_some() {
        create_protected(path, HOST_SDDL)?;
    } else {
        match fs::create_dir(path) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => (),
            result => result?,
        }
    }
    // A competing creator may have won the race.
    let created = open()?;
    if created.is_none() {
        return Err(Error::other("missing host directory after creation"));
    }
    Ok(created)
}

/// The installer also uses this with a current-user path. No implicit shell
/// lookup here: standalone transaction fixtures supply their own isolated root.
pub(crate) fn prepare_host(dir: &Path, machine: bool, create: bool) -> Result<bool> {
    let parent = dir
        .parent()
        .ok_or_else(|| Error::other("missing Airhand parent"))?;
    let base = parent
        .parent()
        .ok_or_else(|| Error::other("missing data root"))?;
    if !check_entry(base, None, true)? {
        return Err(Error::other("missing data root"));
    }
    let Some(_parent) = directory(parent, machine.then_some(Protection::Parent), create)? else {
        return Ok(false);
    };
    let policy = machine.then_some(Protection::Host);
    let Some(_host) = directory(dir, policy, create)? else {
        return Ok(false);
    };
    for name in HOST_FILES {
        check_entry(&dir.join(name), policy, false)?;
    }
    if machine {
        // Also opened for writing by the service. This synchronization file
        // is not a profile and must never be deleted beneath a writer.
        check_entry(&dir.join(".write.lock"), policy, false)?;
    }
    Ok(true)
}

fn program_data() -> Result<PathBuf> {
    let base = folder(0x23)?; // CSIDL_COMMON_APPDATA
    if !matches!(base.components().next(), Some(std::path::Component::Prefix(p))
        if matches!(p.kind(), std::path::Prefix::Disk(_)))
    {
        return Err(Error::other("expected local ProgramData"));
    }
    for path in base.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if !check_entry(path, Some(Protection::Parent), true)? {
            return Err(Error::other("missing ProgramData ancestor"));
        }
    }
    Ok(base)
}

/// Current user's local (not roaming) application data.
pub fn local_app_data() -> Result<PathBuf> {
    folder(0x1c) // CSIDL_LOCAL_APPDATA
}

/// Before elevating a registered third-party uninstaller, check the
/// executable and each Program Files directory, not just its path prefix.
pub fn check_program_file(file: &Path) -> Result<()> {
    if !matches!(file.components().next(), Some(std::path::Component::Prefix(p))
        if matches!(p.kind(), std::path::Prefix::Disk(_)))
        || file
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return Err(Error::other("invalid program path"));
    }
    let lower = PathBuf::from(file.to_string_lossy().to_lowercase());
    let roots = [folder(0x26)?, folder(0x2a)?];
    let root = roots
        .iter()
        .find(|root| lower.starts_with(root.to_string_lossy().to_lowercase()))
        .ok_or_else(|| Error::other("expected an installation in Program Files"))?;
    for entry in file
        .ancestors()
        .take_while(|p| p.components().count() >= root.components().count())
    {
        if !check_entry(entry, Some(Protection::Program), entry != file)? {
            return Err(Error::other("missing program file"));
        }
    }
    Ok(())
}

/// Resolve only. Call `check_host_dir` for reads or `ensure_host_dir` before writing.
pub fn host_dir() -> Result<PathBuf> {
    Ok(program_data()?.join("Airhand").join("host"))
}

/// Check an existing machine host tree without creating or changing anything.
pub fn check_host_dir() -> Result<()> {
    prepare_host(&host_dir()?, true, false).map(drop)
}

/// Securely provision the host tree for the installer or the system service.
pub fn ensure_host_dir() -> Result<()> {
    prepare_host(&host_dir()?, true, true).map(drop)
}

/// The display driver shares the Airhand parent, never the host directory.
pub fn virtual_display_dir() -> Result<PathBuf> {
    display_dir(false)
}

pub fn ensure_virtual_display_dir() -> Result<PathBuf> {
    display_dir(true)
}

fn display_dir(create: bool) -> Result<PathBuf> {
    let parent = program_data()?.join("Airhand");
    let dir = parent.join("VirtualDisplay");
    let Some(_guard) = directory(&parent, Some(Protection::Parent), create)? else {
        return Ok(dir);
    };
    if create && !check_entry(&dir, Some(Protection::Host), true)? {
        create_protected(&dir, DISPLAY_SDDL)?;
    }
    if check_entry(&dir, Some(Protection::Host), true)? {
        check_entry(&dir.join("vdd_settings.xml"), Some(Protection::Host), false)?;
    } else if create {
        return Err(Error::other("missing display directory after creation"));
    }
    Ok(dir)
}

#[test]
#[ignore = "read-only inspection of Windows known-folder ACLs"]
fn check_machine_locations_without_provisioning() {
    check_host_dir().unwrap();
    assert_ne!(host_dir().unwrap(), virtual_display_dir().unwrap());
    assert!(local_app_data().unwrap().is_absolute());
}

#[test]
fn parent_guard_allows_creating_a_child() {
    // Exercise the share flags on a synthetic ordinary directory. No known
    // folder lookup, elevation, ACL modification or real installation.
    let dir = std::env::temp_dir().join(format!(".test-parent-guard-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let parent = open_entry(&dir, None, true, true).unwrap().unwrap();
    let child = dir.join("host");
    let created = fs::create_dir(&child);
    let writer = File::options()
        .access_mode(2) // FILE_ADD_FILE
        .custom_flags(0x0200_0000)
        .open(&dir);
    drop(parent);
    let error = writer.err().and_then(|err| err.raw_os_error());
    if created.is_ok() {
        fs::remove_dir(child).unwrap();
    }
    fs::remove_dir(dir).unwrap();
    created.unwrap();
    assert_eq!(error, Some(32)); // ERROR_SHARING_VIOLATION
}

#[test]
fn service_accepts_only_protected_owners_and_writers() {
    // Parse synthetic descriptors in memory. No real machine path or ACL.
    fn allows(sddl: &str, policy: Protection) -> bool {
        let text: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
        let (mut sd, mut acl, mut owner) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        let (mut present, mut default) = (0, 0);
        unsafe {
            assert_ne!(
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    text.as_ptr(),
                    1,
                    &mut sd,
                    ptr::null_mut()
                ),
                0
            );
            assert_ne!(GetSecurityDescriptorOwner(sd, &mut owner, &mut default), 0);
            assert_ne!(
                GetSecurityDescriptorDacl(sd, &mut present, &mut acl, &mut default),
                0
            );
            let ok = protected(owner, acl, policy);
            LocalFree(sd);
            ok
        }
    }
    use Protection::*;
    for policy in [Host, Program, Parent] {
        assert!(allows(HOST_SDDL, policy));
        assert!(allows(DISPLAY_SDDL, policy));
        assert!(!allows("O:BUD:(A;;FA;;;SY)(A;;FA;;;BA)", policy));
        assert!(!allows("O:BAD:(A;;FA;;;BA)(A;;0x40;;;BU)", policy));
        assert!(!allows("O:SYD:(A;;FA;;;SY)(A;;WD;;;WD)", policy));
    }
    // Default inherited ProgramData grants allow adding siblings but not
    // deleting/replacing the protected host. Don't loosen the host itself.
    let shared = "O:BAD:(A;;FA;;;BA)(A;OICI;FRFX;;;BU)(A;CI;0x116;;;BU)(A;OICIIO;FA;;;CO)";
    assert!(allows(shared, Parent));
    for policy in [Host, Program] {
        assert!(!allows(shared, policy));
        assert!(!allows("O:BAD:(A;;FA;;;BA)(A;;FW;;;BU)", policy));
    }
}
