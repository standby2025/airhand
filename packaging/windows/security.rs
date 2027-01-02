//! An elevated service must never run from an unprivileged directory, even
//! when the path came from /D= or a previous registration. Check each
//! existing component, not just the textual "Program Files\" prefix.

use crate::machine::{self, Protection, wide};
use std::io::{Error, Result};
use std::path::{Path, PathBuf};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetLongPathNameW(short: *const u16, long: *mut u16, size: u32) -> u32;
}

fn folder(id: i32) -> Result<PathBuf> {
    Ok(machine::folder(id)?.to_string_lossy().to_lowercase().into())
}

/// Use the same type, reparse and ACL checks as the machine data tree.
pub fn check_entry(path: &Path, machine: bool, directory: bool) -> Result<()> {
    machine::check_entry(path, machine.then_some(Protection::Program), directory).map(drop)
}

fn local_directory(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() > 3
        && bytes[0].is_ascii_alphabetic()
        && &bytes[1..3] == b":\\"
        && text[3..].split('\\').all(|part| {
            !part.is_empty() && !part.ends_with(['.', ' ']) && !part.contains([':', '/', '"'])
        })
}

pub fn check_root(path: &Path, machine: bool, host: &Path) -> Result<()> {
    let text = path.to_str().ok_or_else(|| Error::other("invalid path"))?;
    if !local_directory(text) {
        return Err(Error::other(
            "expected an absolute local installation directory",
        ));
    }
    let lower = PathBuf::from(text.to_lowercase());
    // A custom /D= must keep the program separate from application data.
    let data = host
        .parent()
        .ok_or_else(|| Error::other("invalid host path"))?;
    if ["host", "controller", "preferences"]
        .iter()
        .any(|dir| lower.starts_with(data.join(dir).to_string_lossy().to_lowercase()))
    {
        return Err(Error::other("cannot install into application data"));
    }
    let programs = [folder(0x26)?, folder(0x2a)?]; // CSIDL_PROGRAM_FILES, CSIDL_PROGRAM_FILESX86
    let inside = programs.iter().find(|base| lower.starts_with(base));
    if machine != inside.is_some() || programs.contains(&lower) || lower.starts_with(folder(0x24)?)
    {
        return Err(Error::other("wrong installation scope for this path"));
    }
    for part in path
        .ancestors()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .skip(1)
    {
        let protected =
            inside.is_some_and(|base| part.components().count() >= base.components().count());
        check_entry(part, protected, true)?;
        if part.try_exists()? {
            // Don't allow a short-name alias to bypass the scope test.
            let mut long = [0; 260];
            // SAFETY: input is NUL-terminated; output capacity is in WCHARs.
            let n =
                unsafe { GetLongPathNameW(wide(part).as_ptr(), long.as_mut_ptr(), 260) } as usize;
            if n == 0
                || n >= long.len()
                || String::from_utf16_lossy(&long[..n]).to_lowercase()
                    != part.to_string_lossy().to_lowercase()
            {
                return Err(Error::other("cannot verify long installation path"));
            }
        }
    }
    Ok(())
}

#[test]
fn reject_ambiguous_paths() {
    assert!(local_directory(r"C:\Program Files\Airhand"));
    assert!(local_directory(r"D:\应用\Airhand"));
    for path in [
        r"C:\",
        "Airhand",
        r"C:Airhand",
        r"\\server\share",
        r"\\?\C:\a",
        r"C:\Program Files\..\Temp",
        r"C:\A.\B",
        r"C:\A \B",
        r"C:\A:stream",
        r"C:\A/../B",
    ] {
        assert!(!local_directory(path), "{path}");
    }
}
