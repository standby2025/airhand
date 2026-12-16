//! 没有设置 `AIRHAND_SERVER_FP` 时，第一次连上中转服务器时记下它的证书指纹（见 `airhand_link::net` 的模块说明），
//! 存在一个文件里（`AIRHAND_SERVER_TRUST`，Docker 镜像里是 `/data/server-trust.txt`）：重启之后也只认这个指纹，
//! 服务器的证书变了就拒绝连接。服务器确实换了证书时删掉这个文件（或者在网页设置里重新保存服务器地址 / 清空指纹）。
//!
//! 文件只有一行：`服务器地址 指纹`。换了服务器地址就重新记。

use std::path::PathBuf;
use std::sync::Mutex;

use airhand_link::net::{TrustStore, format_fingerprint, parse_fingerprint};
use tracing::{info, warn};

pub struct FileTrust {
    path: Option<PathBuf>,
    mem: Mutex<Option<(String, [u8; 32])>>,
}

impl FileTrust {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path: Some(path),
            mem: Mutex::new(None),
        }
    }

    pub fn memory() -> Self {
        Self {
            path: None,
            mem: Mutex::new(None),
        }
    }

    fn read_file(&self, server: &str) -> Option<[u8; 32]> {
        let path = self.path.as_ref()?;
        let text = std::fs::read_to_string(path).ok()?;
        let (saved, fp) = text.trim().rsplit_once(char::is_whitespace)?;
        if saved.trim() != server {
            return None;
        }
        parse_fingerprint(fp).ok()?
    }

    /// 读取当前为 `server` 记住的 64 位十六进制指纹（用于界面展示“第一次连接时记住的证书”）。
    pub fn remembered_hex(&self, server: &str) -> Option<String> {
        self.load(server).map(|fp| format_fingerprint(&fp))
    }

    /// 清除记住的指纹（用户在设置中重新以“不固定指纹”保存时，允许重新信任服务器的新证书）。
    pub fn clear(&self) {
        *self.mem.lock().unwrap() = None;
        if let Some(path) = &self.path
            && path.exists()
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl TrustStore for FileTrust {
    fn load(&self, server: &str) -> Option<[u8; 32]> {
        if let Some((s, fp)) = &*self.mem.lock().unwrap()
            && s == server
        {
            return Some(*fp);
        }
        let fp = self.read_file(server)?;
        *self.mem.lock().unwrap() = Some((server.to_string(), fp));
        Some(fp)
    }

    fn save(&self, server: &str, fp: [u8; 32]) {
        *self.mem.lock().unwrap() = Some((server.to_string(), fp));
        let Some(path) = &self.path else {
            return;
        };
        let line = format!("{server} {}\n", format_fingerprint(&fp));
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(path, line));
        match written {
            Ok(()) => info!(
                "remembered the relay server's certificate fingerprint in {}",
                path.display()
            ),
            Err(e) => warn!(
                "can't save the relay server's certificate fingerprint to {} ({e}); it's only remembered until restart",
                path.display()
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_and_clears_per_server_across_restarts() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir()
            .join(format!("airhand-web-trust-{}-{nanos}", std::process::id()))
            .join("server-trust.txt");
        let a = FileTrust::new(path.clone());
        assert_eq!(a.load("relay:4433"), None);
        a.save("relay:4433", [7; 32]);
        assert_eq!(a.remembered_hex("relay:4433").unwrap().len(), 64);
        // 重新启动：从文件里读
        let b = FileTrust::new(path.clone());
        assert_eq!(b.load("relay:4433"), Some([7; 32]));
        assert_eq!(b.load("other:4433"), None);
        b.clear();
        assert_eq!(b.load("relay:4433"), None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
