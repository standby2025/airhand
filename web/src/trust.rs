//! 没有设置 `AIRHAND_SERVER_FP` 时，第一次连上中转服务器时记下它的证书指纹（见 `airhand_link::net` 的模块说明），
//! 存在一个文件里（`AIRHAND_SERVER_TRUST`，Docker 镜像里是 `/data/server-trust.txt`）：重启之后也只认这个指纹，
//! 服务器的证书变了就拒绝连接。服务器确实换了证书时删掉这个文件（或者设置 `AIRHAND_SERVER_FP`）。
//!
//! 文件只有一行：`服务器地址 指纹`。换了服务器地址就重新记。

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use airhand_link::net::{TrustStore, format_fingerprint, parse_fingerprint};
use airhand_paths::{read_regular, write_atomic, write_new};
use anyhow::{Context, Result, ensure};
use tracing::{error, info};

type Pin = (String, [u8; 32]);

pub struct FileTrust {
    path: PathBuf,
    saved: Mutex<Option<Pin>>,
}

impl FileTrust {
    /// `TrustStore::load` 的 None 只能表示首次连接，因此必须在启动时完成有可能出错的读取。
    pub fn new(path: PathBuf) -> Result<Self> {
        let saved = read(&path)
            .with_context(|| format!("can't load relay trust from {}", path.display()))?;
        Ok(Self {
            path,
            saved: Mutex::new(saved),
        })
    }
}

fn valid_server(server: &str) -> bool {
    !server.contains(|c: char| c.is_whitespace() || c.is_control())
        && server.rsplit_once(':').is_some_and(|(host, port)| {
            !host.is_empty()
                && port.len() <= 5
                && port.bytes().all(|c| c.is_ascii_digit())
                && port.parse::<u16>().is_ok_and(|p| p != 0)
        })
}

fn read(path: &Path) -> Result<Option<Pin>> {
    let Some(bytes) = read_regular(path, 4096)? else {
        return Ok(None);
    };
    let line = std::str::from_utf8(&bytes)?.trim();
    let (server, text) = line
        .split_once([' ', '\t'])
        .context("invalid relay trust record")?;
    let text = text.trim_start_matches([' ', '\t']);
    ensure!(
        valid_server(server) && text.bytes().all(|c| c.is_ascii_hexdigit() || c == b':'),
        "invalid relay trust record"
    );
    let fp = parse_fingerprint(text)?.context("missing relay certificate fingerprint")?;
    Ok(Some((server.to_owned(), fp)))
}

impl TrustStore for FileTrust {
    fn load(&self, server: &str) -> Option<[u8; 32]> {
        self.saved
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(saved, _)| saved == server)
            .map(|(_, fp)| *fp)
    }

    fn save(&self, server: &str, fp: [u8; 32]) {
        if let Err(e) = self.try_save(server, fp) {
            error!("can't remember the relay certificate: {e:#}");
        }
    }

    fn try_save(&self, server: &str, fp: [u8; 32]) -> Result<()> {
        ensure!(valid_server(server), "invalid relay server address");
        // 多个标签页可能同时第一次连上。只接受第一个成功落盘的指纹，
        // 写失败则让这次握手失败，绝不退回仅在内存中信任。
        let mut saved = self.saved.lock().unwrap();
        ensure!(
            read(&self.path)? == *saved,
            "relay trust at {} changed on disk; restart the console",
            self.path.display()
        );
        if let Some((name, previous)) = saved.as_ref()
            && name == server
        {
            ensure!(fp == *previous, "conflicting first relay certificate");
            return Ok(());
        }
        let line = format!("{server} {}\n", format_fingerprint(&fp));
        if saved.is_none() {
            write_new(&self.path, line.as_bytes())?;
        } else {
            // 仅在明确切换到另一个中转地址时替换记录。
            write_atomic(&self.path, line.as_bytes())?;
        }
        *saved = Some((server.to_owned(), fp));
        info!(
            "remembered the relay server's certificate fingerprint in {}",
            self.path.display()
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_per_server_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("web/server-trust.txt");
        let a = FileTrust::new(path.clone()).unwrap();
        assert_eq!(a.load("relay:4433"), None);
        a.try_save("relay:4433", [7; 32]).unwrap();
        a.try_save("relay:4433", [7; 32]).unwrap();
        assert!(a.try_save("relay:4433", [8; 32]).is_err());
        // 重新启动：从文件里读
        let b = FileTrust::new(path.clone()).unwrap();
        assert_eq!(b.load("relay:4433"), Some([7; 32]));
        assert_eq!(b.load("other:4433"), None);
        b.try_save("[::1]:4433", [8; 32]).unwrap();
        let c = FileTrust::new(path).unwrap();
        assert_eq!(c.load("[::1]:4433"), Some([8; 32]));
        assert_eq!(c.load("relay:4433"), None);
    }

    #[test]
    fn invalid_or_inaccessible_trust_is_not_first_use() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trust");
        let fp = "ab".repeat(32);
        for invalid in [
            "",
            "bad",
            "relay:4433 :",
            "other:4433 broken",
            &format!("relay:4433\n{fp}"),
            &format!("relay:0 {fp}"),
            &format!("relay:4433 {fp}\nother:4433 {fp}"),
        ] {
            std::fs::write(&path, invalid).unwrap();
            assert!(FileTrust::new(path.clone()).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), invalid);
        }
        assert!(FileTrust::new(dir.path().to_owned()).is_err());
    }

    #[test]
    fn only_one_first_certificate_can_win() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trust");
        let store = FileTrust::new(path.clone()).unwrap();
        std::thread::scope(|scope| {
            let a = scope.spawn(|| store.try_save("relay:4433", [1; 32]));
            let b = scope.spawn(|| store.try_save("relay:4433", [2; 32]));
            assert_ne!(a.join().unwrap().is_ok(), b.join().unwrap().is_ok());
        });
        let restart = FileTrust::new(path).unwrap();
        assert_eq!(restart.load("relay:4433"), store.load("relay:4433"));
    }

    #[test]
    fn failed_commit_never_updates_memory_or_replaces_new_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trust");
        let store = FileTrust::new(path.clone()).unwrap();
        std::fs::write(&path, b"unreadable state").unwrap();
        assert!(store.try_save("relay:4433", [7; 32]).is_err());
        assert_eq!(store.load("relay:4433"), None);
        assert_eq!(std::fs::read(&path).unwrap(), b"unreadable state");
    }
}
