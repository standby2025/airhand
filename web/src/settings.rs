//! 网页控制台运行时配置：主中转服务器、附加中转服务器列表（`v0.4.7` 多中继）、证书指纹与已保存设备列表。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use airhand_link::LinkConfig;
use airhand_link::net::{MemoryTrust, TrustStore, format_fingerprint, parse_fingerprint};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tracing::{info, warn};

use crate::trust::FileTrust;

const MAX_RELAYS: usize = 16;

/// 与前端 `client/src/lib/api.ts` 的 `Relay` 一一对应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayDto {
    #[serde(default)]
    pub name: String,
    pub server: String,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub remembered: Option<String>,
}

impl RelayDto {
    fn normalize(&mut self) -> Result<()> {
        self.server = validate_server_address(&self.server)?;
        ensure!(self.server.len() <= 512, "server address too long");
        self.fingerprint = normalize_fingerprint(&self.fingerprint)?;
        self.name = self.name.trim().to_owned();
        ensure!(
            self.name.chars().count() <= 60 && !self.name.chars().any(char::is_control),
            "invalid server name"
        );
        if let Some(rem) = &self.remembered {
            match parse_fingerprint(rem).ok().flatten() {
                Some(fp) => self.remembered = Some(format_fingerprint(&fp)),
                None => bail!("invalid remembered certificate fingerprint"),
            }
        }
        Ok(())
    }
}

/// 与前端 `client/src/lib/api.ts` 的 `ServerConfig` 一一对应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerConfigDto {
    pub relays: Vec<RelayDto>,
    pub server: String,
    pub fingerprint: String,
    pub remembered: Option<String>,
    pub default_server: String,
    pub default_fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedSettings {
    server: String,
    fingerprint: String,
    #[serde(default)]
    relays: Vec<RelayDto>,
    #[serde(default)]
    devices: Vec<serde_json::Value>,
}

pub struct WebSettings {
    default_server: String,
    default_fingerprint: String,
    name: String,
    os: String,
    file_path: Option<PathBuf>,
    trust: Arc<FileTrust>,
    state: Mutex<PersistedSettings>,
    link_tx: watch::Sender<Arc<LinkConfig>>,
    relays_tx: watch::Sender<Vec<RelayDto>>,
}

/// 校验 `host:port`（规则与前端 `server-config.ts` 的 `validServer` 一致）。
pub fn validate_server_address(value: &str) -> Result<String> {
    let s = value.trim();
    let Some((host, port_str)) = s.rsplit_once(':') else {
        bail!("invalid server address: expected host:port");
    };
    ensure!(!host.is_empty(), "invalid server address: missing host");
    let port: u16 = port_str
        .parse()
        .context("invalid server port: expected 1..65535")?;
    ensure!(port >= 1, "invalid server port: 0 is not allowed");
    ensure!(
        !host.chars().any(|c| c.is_whitespace() || c.is_control()),
        "invalid server address: host contains whitespace or control characters"
    );
    let bracketed = host.starts_with('[');
    ensure!(
        bracketed == host.ends_with(']') && (bracketed || !host.contains(':')),
        "invalid server address: IPv6 addresses must be enclosed in brackets"
    );
    Ok(s.to_string())
}

/// 规范化证书指纹：空字符串返回 `""`，否则必须为 64 位十六进制（返回小写无分隔符）。
pub fn normalize_fingerprint(value: &str) -> Result<String> {
    match parse_fingerprint(value)? {
        Some(bytes) => Ok(format_fingerprint(&bytes)),
        None => Ok(String::new()),
    }
}

fn contains_relay(list: &[RelayDto], server: &str) -> bool {
    list.iter().any(|r| r.server.eq_ignore_ascii_case(server))
}

fn sanitize_loaded_relays(raw: Vec<RelayDto>, primary: &str) -> Vec<RelayDto> {
    let mut out = Vec::new();
    for mut r in raw.into_iter().take(MAX_RELAYS) {
        if r.normalize().is_ok()
            && !r.server.eq_ignore_ascii_case(primary)
            && !contains_relay(&out, &r.server)
        {
            out.push(r);
        }
    }
    out
}

struct RelayTrust {
    memory: MemoryTrust,
    settings: Weak<WebSettings>,
}

impl TrustStore for RelayTrust {
    fn load(&self, server: &str) -> Option<[u8; 32]> {
        self.memory.load(server)
    }

    fn save(&self, server: &str, fp: [u8; 32]) {
        self.memory.save(server, fp);
        if let Some(settings) = self.settings.upgrade() {
            settings.remember_relay(server, &fp);
        }
    }
}

impl WebSettings {
    pub fn new(
        default_server: String,
        default_fingerprint: String,
        name: String,
        os: String,
        state_dir: Option<PathBuf>,
        trust: Arc<FileTrust>,
    ) -> Result<Arc<Self>> {
        let default_server = validate_server_address(&default_server)
            .unwrap_or_else(|_| default_server.trim().to_string());
        let default_fingerprint = normalize_fingerprint(&default_fingerprint)
            .context("invalid AIRHAND_SERVER_FP")?;

        let file_path = state_dir.map(|d| d.join("web-settings.json"));
        let initial = if let Some(path) = &file_path
            && path.is_file()
        {
            match std::fs::read_to_string(path)
                .ok()
                .and_then(|t| serde_json::from_str::<PersistedSettings>(&t).ok())
            {
                Some(mut saved) => {
                    if let Ok(srv) = validate_server_address(&saved.server)
                        && let Ok(fp) = normalize_fingerprint(&saved.fingerprint)
                    {
                        saved.server = srv;
                        saved.fingerprint = fp;
                        saved.relays = sanitize_loaded_relays(saved.relays, &saved.server);
                        saved
                    } else {
                        warn!(
                            "ignoring invalid server settings in {}, falling back to defaults",
                            path.display()
                        );
                        let relays = sanitize_loaded_relays(saved.relays, &default_server);
                        PersistedSettings {
                            server: default_server.clone(),
                            fingerprint: default_fingerprint.clone(),
                            relays,
                            devices: saved.devices,
                        }
                    }
                }
                None => PersistedSettings {
                    server: default_server.clone(),
                    fingerprint: default_fingerprint.clone(),
                    relays: Vec::new(),
                    devices: Vec::new(),
                },
            }
        } else {
            PersistedSettings {
                server: default_server.clone(),
                fingerprint: default_fingerprint.clone(),
                relays: Vec::new(),
                devices: Vec::new(),
            }
        };

        let link = Self::build_link(
            &initial.server,
            &initial.fingerprint,
            &name,
            &os,
            trust.clone(),
        )?;
        let (link_tx, _) = watch::channel(link);
        let (relays_tx, _) = watch::channel(initial.relays.clone());

        Ok(Arc::new(Self {
            default_server,
            default_fingerprint,
            name,
            os,
            file_path,
            trust,
            state: Mutex::new(initial),
            link_tx,
            relays_tx,
        }))
    }

    fn build_link(
        server: &str,
        fingerprint: &str,
        name: &str,
        os: &str,
        trust: Arc<FileTrust>,
    ) -> Result<Arc<LinkConfig>> {
        let mut link = LinkConfig::new(server, fingerprint, name.to_string(), os.to_string())?;
        if !link.pinned() {
            link = link.with_store(trust);
        }
        Ok(Arc::new(link))
    }

    fn persist_locked(&self, st: &PersistedSettings) -> Result<()> {
        let Some(path) = &self.file_path else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("can't create settings dir {}", dir.display()))?;
        }
        let tmp = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(st)?;
        std::fs::write(&tmp, bytes)
            .with_context(|| format!("can't write {}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, path)
            .with_context(|| format!("can't save {}", path.display()))?;
        Ok(())
    }

    pub fn link(&self) -> Arc<LinkConfig> {
        self.link_tx.borrow().clone()
    }

    pub fn watch_link(&self) -> watch::Receiver<Arc<LinkConfig>> {
        self.link_tx.subscribe()
    }

    pub fn watch_relays(&self) -> watch::Receiver<Vec<RelayDto>> {
        self.relays_tx.subscribe()
    }

    pub fn relay_link(
        self: &Arc<Self>,
        server: &str,
    ) -> Option<(Arc<LinkConfig>, String, String)> {
        let r = {
            let st = self.state.lock().unwrap();
            st.relays.iter().find(|r| r.server == server)?.clone()
        };
        let mut link =
            LinkConfig::new(&r.server, &r.fingerprint, self.name.clone(), self.os.clone()).ok()?;
        if !link.pinned() {
            let remembered = parse_fingerprint(r.remembered.as_deref().unwrap_or("")).ok()?;
            link = link.with_store(Arc::new(RelayTrust {
                memory: MemoryTrust::with(&r.server, remembered),
                settings: Arc::downgrade(self),
            }));
        }
        Some((Arc::new(link), r.server, r.fingerprint))
    }

    fn remember_relay(&self, server: &str, fp: &[u8; 32]) {
        let mut updated_relays = None;
        {
            let mut st = self.state.lock().unwrap();
            if let Some(r) = st
                .relays
                .iter_mut()
                .find(|r| r.server == server && r.fingerprint.is_empty() && r.remembered.is_none())
            {
                r.remembered = Some(format_fingerprint(fp));
                if let Err(e) = self.persist_locked(&st) {
                    warn!("can't persist remembered relay certificate: {e:#}");
                }
                updated_relays = Some(st.relays.clone());
            }
        }
        if let Some(list) = updated_relays {
            let _ = self.relays_tx.send(list);
        }
    }

    pub fn server_config(&self) -> ServerConfigDto {
        let st = self.state.lock().unwrap();
        let remembered = if st.fingerprint.is_empty() {
            self.trust.remembered_hex(&st.server)
        } else {
            None
        };
        ServerConfigDto {
            relays: st.relays.clone(),
            server: st.server.clone(),
            fingerprint: st.fingerprint.clone(),
            remembered,
            default_server: self.default_server.clone(),
            default_fingerprint: self.default_fingerprint.clone(),
        }
    }

    pub fn set_server_config(&self, server: &str, fingerprint: &str) -> Result<ServerConfigDto> {
        let server = validate_server_address(server)?;
        let fingerprint = normalize_fingerprint(fingerprint)?;
        let new_link = Self::build_link(
            &server,
            &fingerprint,
            &self.name,
            &self.os,
            self.trust.clone(),
        )?;

        let (changed, relays_changed) = {
            let mut st = self.state.lock().unwrap();
            let changed = st.server != server || st.fingerprint != fingerprint;
            // 用户主动以空指纹保存（例如服务器重装换了证书）时，清掉旧的 TOFU 记录以便重新信任新证书
            if fingerprint.is_empty() {
                self.trust.clear();
            }
            st.server = server.clone();
            st.fingerprint = fingerprint.clone();
            let prev_len = st.relays.len();
            st.relays.retain(|r| !r.server.eq_ignore_ascii_case(&server));
            let relays_changed = (st.relays.len() != prev_len).then(|| st.relays.clone());
            self.persist_locked(&st)?;
            (changed, relays_changed)
        };

        if let Some(list) = relays_changed {
            let _ = self.relays_tx.send(list);
        }
        if changed {
            info!(
                relay = %server,
                pinned = !fingerprint.is_empty(),
                "updated web console relay server settings"
            );
            let _ = self.link_tx.send(new_link);
        }

        Ok(self.server_config())
    }

    pub fn set_relays(&self, mut relays: Vec<RelayDto>) -> Result<ServerConfigDto> {
        ensure!(relays.len() <= MAX_RELAYS, "too many relay servers");
        let list = {
            let mut st = self.state.lock().unwrap();
            for i in 0..relays.len() {
                relays[i].remembered = None;
                relays[i].normalize()?;
                let srv = &relays[i].server;
                ensure!(
                    !st.server.eq_ignore_ascii_case(srv) && !contains_relay(&relays[..i], srv),
                    "duplicate relay server"
                );
                if relays[i].fingerprint.is_empty()
                    && let Some(prev) = st.relays.iter().find(|p| p.server == *srv)
                {
                    relays[i].remembered.clone_from(&prev.remembered);
                }
            }
            st.relays = relays.clone();
            self.persist_locked(&st)?;
            relays
        };
        let _ = self.relays_tx.send(list);
        Ok(self.server_config())
    }

    pub fn can_persist_devices(&self) -> bool {
        self.file_path.is_some()
    }

    pub fn load_devices(&self) -> Option<Vec<serde_json::Value>> {
        if !self.can_persist_devices() {
            return None;
        }
        Some(self.state.lock().unwrap().devices.clone())
    }

    pub fn save_devices(&self, devices: Vec<serde_json::Value>) -> Result<()> {
        if !self.can_persist_devices() {
            return Ok(());
        }
        let mut st = self.state.lock().unwrap();
        // 限制保存上限，避免异常请求塞爆状态文件
        st.devices = devices.into_iter().take(256).collect();
        self.persist_locked(&st)
    }

    pub fn is_using_loopback_relay(&self) -> bool {
        let st = self.state.lock().unwrap();
        st.server.starts_with("127.0.0.1:")
            || st.server.starts_with("localhost:")
            || st.server.starts_with("[::1]:")
    }
}

pub fn default_state_dir(cert_env: Option<&str>, explicit_dir: Option<&str>) -> Option<PathBuf> {
    if let Some(dir) = explicit_dir {
        return Some(PathBuf::from(dir));
    }
    cert_env.and_then(|c| Path::new(c).parent().map(Path::to_path_buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_and_fp_validation() {
        assert_eq!(
            validate_server_address(" relay.example.com:4433 ").unwrap(),
            "relay.example.com:4433"
        );
        assert_eq!(
            validate_server_address("[2001:db8::1]:4433").unwrap(),
            "[2001:db8::1]:4433"
        );
        assert!(validate_server_address("relay.example.com").is_err());
        assert!(validate_server_address("relay.example.com:0").is_err());
        assert!(validate_server_address("2001:db8::1:4433").is_err());
        assert_eq!(normalize_fingerprint("").unwrap(), "");
        let raw_fp = "AA:".repeat(31) + "BB";
        assert_eq!(normalize_fingerprint(&raw_fp).unwrap().len(), 64);
        assert!(normalize_fingerprint("1234").is_err());
    }

    #[test]
    fn multi_relays_validation_and_trust() {
        let s = WebSettings::new(
            "main.example.com:4433".into(),
            String::new(),
            "Web".into(),
            "linux".into(),
            None,
            Arc::new(FileTrust::memory()),
        )
        .unwrap();
        assert!(
            s.set_relays(vec![RelayDto {
                name: "Dup".into(),
                server: "MAIN.example.com:4433".into(),
                fingerprint: String::new(),
                remembered: None,
            }])
            .is_err()
        );
        let cfg = s
            .set_relays(vec![RelayDto {
                name: " Extra ".into(),
                server: " extra.example.com:4433 ".into(),
                fingerprint: String::new(),
                remembered: Some("aa".repeat(32)),
            }])
            .unwrap();
        assert_eq!(cfg.relays.len(), 1);
        assert_eq!(cfg.relays[0].name, "Extra");
        assert_eq!(cfg.relays[0].server, "extra.example.com:4433");
        // 客户端提交的 remembered 不会被采信
        assert_eq!(cfg.relays[0].remembered, None);

        let (link, _, _) = s.relay_link("extra.example.com:4433").unwrap();
        let airhand_link::net::Trust::FirstUse(store) = &link.trust else {
            panic!("expected FirstUse");
        };
        store.save("extra.example.com:4433", [0x11; 32]);
        assert_eq!(
            s.server_config().relays[0].remembered.as_deref(),
            Some("11".repeat(32).as_str())
        );
    }
}
