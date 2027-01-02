//! 网页控制台的身份：端到端加密的静态密钥（见 `airhand_link::secure`）。所有标签页共用一个：
//! 被控端把它当成一台控制端，配对过一次之后，用这个网页控制台的人都不用再输配对码（网页控制台自己的访问密码见 [`crate::auth`]）。
//!
//! 保存在一个文件里（`AIRHAND_WEB_IDENTITY`，默认是网页控制台数据目录里的 `controller-key.txt`），
//! 一行 64 位十六进制的私钥。只有从未创建过文件才生成；读写失败或数据损坏时拒绝启动。

use std::path::Path;

use airhand_link::secure::{Identity, hex, unhex32};
use airhand_paths::{read_regular, write_new};
use anyhow::{Context, Result};
use tracing::info;

pub fn load(path: &Path) -> Result<Identity> {
    if let Some(bytes) = read_regular(path, 1024)
        .with_context(|| format!("can't read the console's identity: {}", path.display()))?
    {
        let key = std::str::from_utf8(&bytes)
            .ok()
            .map(str::trim)
            .filter(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(unhex32)
            .with_context(|| {
                format!(
                    "invalid identity at {}; restore the original file",
                    path.display()
                )
            })?;
        return Ok(Identity::from_private(key));
    }
    let id = Identity::generate();
    write_new(path, hex(id.private()).as_bytes())
        .with_context(|| format!("can't create the console's identity: {}", path.display()))?;
    info!(
        "created the console's end-to-end identity in {}",
        path.display()
    );
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembered_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("web/controller-key.txt");
        let a = load(&path).unwrap();
        let b = load(&path).unwrap();
        assert_eq!(a.public(), b.public());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
    }

    #[test]
    fn corrupt_or_inaccessible_identity_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("controller-key.txt");
        for invalid in [b"".as_slice(), b"broken", &[0xff; 64], &[b'0'; 1025]] {
            std::fs::write(&path, invalid).unwrap();
            assert!(load(&path).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), invalid);
        }
        assert!(load(dir.path()).is_err());
        assert!(load(&path.join("nested")).is_err());
    }
}
