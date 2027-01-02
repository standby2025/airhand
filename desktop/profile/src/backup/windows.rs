//! Unlike the DPAPI-sealed profile, a portable backup cannot simply inherit
//! permissions from the directory chosen in the save dialog.

use std::fs::File;
use std::io::{self, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_TEMPORARY, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetVolumeInformationByHandleW,
};
use windows::Win32::System::SystemServices::FILE_PERSISTENT_ACLS;
use windows::core::{HSTRING, w};

fn create_private(path: &Path) -> io::Result<File> {
    let error = |e: windows::core::Error| io::Error::from_raw_os_error(e.code().0 & 0xffff);
    // SAFETY: the protected DACL grants full access only to the file owner
    // (OW). The descriptor is live through CreateFileW and freed exactly once;
    // the returned handle is owned solely by File.
    unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:P(A;;FA;;;OW)"),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
        .map_err(error)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let result = CreateFileW(
            &HSTRING::from(path),
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
            FILE_SHARE_DELETE | FILE_SHARE_READ | FILE_SHARE_WRITE,
            Some(&attributes),
            CREATE_NEW,
            FILE_ATTRIBUTE_TEMPORARY,
            None,
        );
        LocalFree(Some(HLOCAL(descriptor.0)));
        Ok(File::from_raw_handle(result.map_err(error)?.0))
    }
}

pub(super) fn write_new(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path.parent().context("missing backup directory")?;
    let mut temp = tempfile::Builder::new().make_in(dir, create_private)?;
    let mut flags = 0;
    // SAFETY: temp owns this live handle for the duration of the query.
    unsafe {
        GetVolumeInformationByHandleW(
            HANDLE(temp.as_file().as_raw_handle()),
            None,
            None,
            None,
            Some(&mut flags),
            None,
        )?;
    }
    ensure!(
        flags & FILE_PERSISTENT_ACLS != 0,
        "backup destination does not support private files"
    );
    temp.write_all(data)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(path)?;
    Ok(())
}
