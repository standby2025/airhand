//! Current-user DPAPI with a caller-supplied entropy domain.

use anyhow::{Context, Result, ensure};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

pub fn protect(plaintext: &[u8], entropy: &[u8]) -> Result<Vec<u8>> {
    transform(plaintext, entropy, Operation::Protect)
}

pub fn unprotect(ciphertext: &[u8], entropy: &[u8]) -> Result<Vec<u8>> {
    transform(ciphertext, entropy, Operation::Unprotect)
}

enum Operation {
    Protect,
    Unprotect,
}

fn transform(data: &[u8], entropy: &[u8], operation: Operation) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into()?,
        pbData: data.as_ptr() as *mut u8,
    };
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: entropy.len().try_into()?,
        pbData: entropy.as_ptr() as *mut u8,
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: the two input slices outlive the call. DPAPI allocates the output
    // on success; copy it before freeing it once with LocalFree.
    unsafe {
        match operation {
            Operation::Protect => CryptProtectData(
                &input,
                windows::core::w!("Airhand"),
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
            .context("CryptProtectData")?,
            Operation::Unprotect => CryptUnprotectData(
                &input,
                None,
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
            .context("CryptUnprotectData (was the file copied from another computer?)")?,
        }
        ensure!(!out.pbData.is_null(), "DPAPI returned no data");
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(out.pbData.cast())));
        Ok(bytes)
    }
}
