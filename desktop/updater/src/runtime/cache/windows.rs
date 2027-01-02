//! Pin every component without FILE_SHARE_DELETE. Open reparse points
//! themselves (and reject them), and delete only by the inspected handle.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, Prefix};
use std::ptr;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL, LocalFree,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
    GetTokenInformation, IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser, WinBuiltinAdministratorsSid,
    WinCreatorOwnerRightsSid, WinLocalSystemSid,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, DELETE, FILE_DISPOSITION_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, FileDispositionInfo,
    GetFileInformationByHandle, MoveFileW, READ_CONTROL, SetFileInformationByHandle,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{HSTRING, w};

use super::{Create, Dir, Identity, Kind, Purpose, unsafe_entry};

fn handle(file: &File) -> HANDLE {
    HANDLE(file.as_raw_handle())
}

struct Descriptor(PSECURITY_DESCRIPTOR);

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: both security APIs below allocate their result with LocalAlloc.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0.0)));
        }
    }
}

fn mkdir(path: &Path, create: Create) -> io::Result<()> {
    // Protected, inheritable DACL: owner rights, SYSTEM and Administrators
    // (the latter must be able to run the installer after UAC elevation).
    let dacl = w!("D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the descriptor and string both live through CreateDirectoryW.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(dacl, SDDL_REVISION_1, &mut sd, None)?;
        let _descriptor = Descriptor(sd);
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            ..Default::default()
        };
        match CreateDirectoryW(&HSTRING::from(path.as_os_str()), Some(&attrs)) {
            Err(e)
                if create == Create::IfMissing && e.code() == ERROR_ALREADY_EXISTS.to_hresult() =>
            {
                Ok(())
            }
            result => Ok(result?),
        }
    }
}

fn check_owner(file: &File, private: bool) -> io::Result<()> {
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let mut owner = PSID::default();
    let mut acl = ptr::null_mut();
    // SAFETY: the owner, ACL and ACEs belong to the returned descriptor.
    // TOKEN_USER and its variable-length SID fit in this aligned buffer
    // (SECURITY_MAX_SID_SIZE is 68 bytes). Do not retain any borrowed SID.
    unsafe {
        GetSecurityInfo(
            handle(file),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut acl),
            None,
            Some(&mut sd),
        )
        .ok()?;
        let _descriptor = Descriptor(sd);
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let mut user = [0_u64; 16];
        let result = GetTokenInformation(
            token,
            TokenUser,
            Some(user.as_mut_ptr().cast()),
            size_of_val(&user) as u32,
            &mut 0,
        );
        let _ = CloseHandle(token);
        result?;
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        if owner.0.is_null() || EqualSid(owner, sid).is_err() || acl.is_null() {
            return Err(unsafe_entry());
        }
        if private {
            for index in 0..u32::from((*acl).AceCount) {
                let mut ace = ptr::null_mut();
                GetAce(acl, index, &mut ace)?;
                // Only the simple access-allowed ACEs created above.
                if (*ace.cast::<ACE_HEADER>()).AceType != 0 {
                    return Err(unsafe_entry());
                }
                let sid =
                    PSID(ptr::addr_of_mut!((*ace.cast::<ACCESS_ALLOWED_ACE>()).SidStart).cast());
                if EqualSid(sid, owner).is_err()
                    && !IsWellKnownSid(sid, WinCreatorOwnerRightsSid).as_bool()
                    && !IsWellKnownSid(sid, WinLocalSystemSid).as_bool()
                    && !IsWellKnownSid(sid, WinBuiltinAdministratorsSid).as_bool()
                {
                    return Err(unsafe_entry());
                }
            }
        }
    }
    Ok(())
}

pub(super) fn open_dir(
    parent: Option<&Dir>,
    path: &Path,
    kind: Kind,
    create: Create,
) -> io::Result<File> {
    if parent.is_none() {
        if !matches!(path.components().next(), Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        {
            return Err(unsafe_entry());
        }
    } else {
        let name = path.file_name().ok_or_else(unsafe_entry)?.to_string_lossy();
        if name.contains(':') || name.ends_with(['.', ' ']) {
            return Err(unsafe_entry());
        }
    }
    // Attribute-only opens do not participate in Windows sharing checks.
    let mut access = FILE_READ_ATTRIBUTES.0 | FILE_LIST_DIRECTORY.0;
    if kind != Kind::Ancestor {
        access |= READ_CONTROL.0;
    }
    if kind == Kind::Job {
        access |= DELETE.0;
    }
    // MoveFile opens the destination directory for FILE_ADD_FILE. Keep the
    // directory itself pinned (no FILE_SHARE_DELETE), without vetoing our own
    // rename from download.part to installer.exe.
    let share = if kind == Kind::Job {
        FILE_SHARE_READ | FILE_SHARE_WRITE
    } else {
        FILE_SHARE_READ
    };
    let open = || {
        OpenOptions::new()
            .access_mode(access)
            .share_mode(share.0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)
    };
    if create == Create::Exclusive {
        mkdir(path, create)?;
    }
    let dir = match open() {
        Err(e) if create == Create::IfMissing && e.kind() == io::ErrorKind::NotFound => {
            mkdir(path, create)?;
            open()?
        }
        result => result?,
    };
    let meta = dir.metadata()?;
    if !meta.is_dir() || airhand_paths::is_link(&meta) {
        return Err(unsafe_entry());
    }
    if kind != Kind::Ancestor {
        check_owner(&dir, kind != Kind::Cache)?;
    }
    Ok(dir)
}

pub(super) fn names(dir: &Dir) -> io::Result<impl Iterator<Item = io::Result<OsString>>> {
    Ok(fs::read_dir(&dir.path)?.map(|entry| entry.map(|e| e.file_name())))
}

pub(super) fn open_file(dir: &Dir, name: &str, purpose: Purpose) -> io::Result<File> {
    let access = GENERIC_READ.0
        | match purpose {
            Purpose::New => GENERIC_WRITE.0 | DELETE.0,
            Purpose::Remove => DELETE.0,
            Purpose::Inspect => 0,
        };
    let file = OpenOptions::new()
        .read(true)
        .write(purpose == Purpose::New)
        .create_new(purpose == Purpose::New)
        .access_mode(access)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(dir.path.join(name))?;
    let meta = file.metadata()?;
    if !meta.is_file() || airhand_paths::is_link(&meta) {
        return Err(unsafe_entry());
    }
    check_owner(&file, true)?;
    identity(&file)?;
    Ok(file)
}

pub(super) fn identity(file: &File) -> io::Result<Identity> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the file handle and the output buffer are live.
    unsafe {
        GetFileInformationByHandle(handle(file), &mut info)?;
    }
    if info.nNumberOfLinks != 1 {
        return Err(unsafe_entry());
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok((u64::from(info.dwVolumeSerialNumber), index))
}

pub(super) fn check_path(dir: &Dir) -> io::Result<()> {
    if let Some(parent) = &dir.parent {
        check_path(parent)?;
    }
    if airhand_paths::is_link(&dir.file.metadata()?) {
        return Err(unsafe_entry());
    }
    Ok(())
}

pub(super) fn publish(dir: &Dir, from: &str, to: &str) -> io::Result<()> {
    let path = |name: &str| HSTRING::from(dir.path.join(name).as_os_str());
    // SAFETY: both strings are live. MoveFileW never replaces a destination.
    unsafe {
        MoveFileW(&path(from), &path(to))?;
    }
    Ok(())
}

fn delete(file: &File) -> io::Result<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: set disposition on the exact handle we inspected and locked.
    unsafe {
        SetFileInformationByHandle(
            handle(file),
            FileDispositionInfo,
            ptr::from_ref(&info).cast(),
            size_of_val(&info) as u32,
        )?;
    }
    Ok(())
}

pub(super) fn unlink(_: &Dir, _: &str, file: &File) -> io::Result<()> {
    delete(file)
}

pub(super) fn rmdir(dir: &Dir) -> io::Result<()> {
    delete(&dir.file)
}
