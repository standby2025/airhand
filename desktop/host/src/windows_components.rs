//! Shared by the interactive installer and the terminal helper. Check the
//! actual Authenticode signer, not version-resource strings or a writable
//! sidecar. Signature checks must work offline when opening a terminal.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, os::windows::fs::MetadataExt, path::Path};
use windows::Win32::{
    Foundation::HWND,
    Security::{
        Cryptography::{CERT_NAME_ATTR_TYPE, CertGetNameStringW, szOID_ORGANIZATION_NAME},
        WinTrust::*,
    },
};
use windows::core::{HSTRING, PCWSTR};

pub fn verify_publisher(path: &Path, organization: &str) -> Result<()> {
    let path = HSTRING::from(path);
    let mut file = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(path.as_ptr()),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut file },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_DISABLE_MD2_MD4,
        ..Default::default()
    };
    let mut policy = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: the file and UTF-16 path outlive both calls. All provider
    // pointers are borrowed only until WTD_STATEACTION_CLOSE.
    unsafe {
        let result = WinVerifyTrustEx(HWND::default(), &mut policy, &mut data);
        let publisher = (|| {
            ensure!(result == 0, "invalid Authenticode signature ({result:#x})");
            let provider = WTHelperProvDataFromStateData(data.hWVTStateData);
            ensure!(!provider.is_null(), "missing trust provider");
            let signer = WTHelperGetProvSignerFromChain(provider, 0, false, 0);
            ensure!(!signer.is_null(), "missing signer");
            let leaf = WTHelperGetProvCertFromChain(signer, 0)
                .as_ref()
                .context("missing certificate")?;
            ensure!(!leaf.pCert.is_null(), "missing certificate");
            let mut name = [0u16; 256];
            let n = CertGetNameStringW(
                leaf.pCert,
                CERT_NAME_ATTR_TYPE,
                0,
                Some(szOID_ORGANIZATION_NAME.as_ptr().cast()),
                Some(&mut name),
            ) as usize;
            ensure!(
                n > 1
                    && n < name.len()
                    && name[..n - 1]
                        .iter()
                        .copied()
                        .eq(organization.encode_utf16()),
                "unexpected software publisher"
            );
            Ok(())
        })();
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrustEx(HWND::default(), &mut policy, &mut data);
        publisher
    }
}

pub const FILES: [&str; 3] = ["conpty.dll", "x64/OpenConsole.exe", "arm64/OpenConsole.exe"];
pub const MANIFEST: &str = "version.json";

#[derive(Serialize, Deserialize)]
pub struct Conpty {
    pub version: String,
    pub hashes: [String; 3],
}

impl Conpty {
    pub fn new(version: &str, files: &[Vec<u8>; 3]) -> Self {
        Self {
            version: version.to_owned(),
            hashes: files
                .each_ref()
                .map(|file| format!("{:x}", Sha256::digest(file))),
        }
    }
}

pub fn ordinary(path: &Path, directory: bool) -> Result<bool> {
    let meta = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        other => other?,
    };
    ensure!(
        meta.file_attributes() & 0x400 == 0 && meta.is_dir() == directory,
        "invalid component path"
    );
    Ok(true)
}

pub fn conpty_version(dir: &Path) -> Result<Option<String>> {
    ensure!(dir.is_absolute(), "invalid ConPTY directory");
    if !ordinary(dir, true)? {
        return Ok(None);
    }
    ensure!(
        !ordinary(&dir.join("OpenConsole.exe"), false)?,
        "unexpected OpenConsole.exe"
    );
    for sub in ["x64", "arm64"] {
        ordinary(&dir.join(sub), true)?;
    }
    let manifest = dir.join(MANIFEST);
    if !ordinary(&manifest, false)? {
        ensure!(
            !ordinary(&dir.join(FILES[0]), false)?,
            "missing ConPTY manifest"
        );
        return Ok(None);
    }
    ensure!(
        fs::metadata(&manifest)?.len() <= 4096,
        "invalid ConPTY manifest"
    );
    let info: Conpty = serde_json::from_slice(&fs::read(manifest)?)?;
    ensure!(
        info.version.len() <= 48
            && (3..=4).contains(&info.version.split('.').count())
            && info.version.split('.').all(|n| n.parse::<u32>().is_ok()),
        "invalid ConPTY version"
    );
    for (name, expected) in FILES.into_iter().zip(info.hashes) {
        let path = dir.join(name);
        ensure!(
            ordinary(&path, false)? && fs::metadata(&path)?.len() <= 16 << 20,
            "missing or invalid {name}"
        );
        ensure!(
            format!("{:x}", Sha256::digest(fs::read(&path)?)) == expected,
            "wrong ConPTY file: {name}"
        );
        verify_publisher(&path, "Microsoft Corporation")?;
    }
    Ok(Some(info.version))
}
