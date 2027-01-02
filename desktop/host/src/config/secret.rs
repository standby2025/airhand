//! 被控端的控制码凭据、身份密钥和配对码。Windows 使用运行被控端的账户
//! （服务版是 SYSTEM）的 DPAPI；macOS / Linux 依靠配置文件权限（0600）。
use anyhow::Result;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;

#[derive(Debug, Clone, Copy)]
pub(super) enum Kind {
    Reclaim,
    HostKey,
    Pairing,
}

impl Kind {
    // The relay is a canonical host:port without NULs. Binding it here
    // also catches hand-edited addresses and copied TOML sub-tables.
    fn scope(self, server: &str) -> String {
        let purpose = match self {
            Self::Reclaim => "reclaim",
            Self::HostKey => "identity",
            Self::Pairing => "pairing",
        };
        format!("airhand host v2\0{purpose}\0{server}\0")
    }
}

pub(super) fn seal_bytes(server: &str, data: &[u8], kind: Kind) -> Result<String> {
    let scope = kind.scope(server);
    #[cfg(windows)]
    let data = airhand_profile::dpapi::protect(data, scope.as_bytes())?;
    // On Unix the prefix detects configuration mistakes, not malicious
    // edits by someone who already controls the hosting account.
    #[cfg(not(windows))]
    let data = [scope.as_bytes(), data].concat();
    Ok(STANDARD.encode(data))
}

pub(super) fn open_bytes(server: &str, text: &str, kind: Kind) -> Result<Vec<u8>> {
    let scope = kind.scope(server);
    let raw = STANDARD.decode(text.trim())?;
    #[cfg(windows)]
    let raw = airhand_profile::dpapi::unprotect(&raw, scope.as_bytes())?;
    #[cfg(not(windows))]
    let raw = raw
        .strip_prefix(scope.as_bytes())
        .ok_or_else(|| anyhow::anyhow!("wrong host credential scope"))?
        .to_vec();
    Ok(raw)
}

pub(super) fn seal_reclaim(server: &str, secret: &[u8; 16]) -> Result<String> {
    seal_bytes(server, secret, Kind::Reclaim)
}

pub(super) fn open_reclaim(server: &str, text: &str) -> Result<[u8; 16]> {
    open_bytes(server, text, Kind::Reclaim)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("the secret has the wrong length"))
}

#[test]
fn secrets_are_bound_to_address_and_purpose() {
    let server = "home:4433";
    let encode = |bytes: &[u8]| seal_bytes(server, bytes, Kind::Reclaim).unwrap();
    assert_eq!(open_reclaim(server, &encode(&[7; 16])).unwrap(), [7; 16]);
    assert!(open_reclaim(server, &encode(&[7; 15])).is_err());
    assert!(open_reclaim(server, &encode(&[7; 17])).is_err());
    for kind in [Kind::Reclaim, Kind::HostKey, Kind::Pairing] {
        let sealed = seal_bytes(server, &[7; 16], kind).unwrap();
        assert!(open_bytes("home:443", &sealed, kind).is_err());
        assert!(open_bytes("office:4433", &sealed, kind).is_err());
    }
    let sealed = seal_reclaim(server, &[7; 16]).unwrap();
    assert!(open_bytes(server, &sealed, Kind::HostKey).is_err());
    assert!(open_bytes(server, &sealed, Kind::Pairing).is_err());
}
