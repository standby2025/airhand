//! 集成的本机中转服务器（`airhand-server`）进程管理与配置。
//!
//! 当 `AIRHAND_RELAY_BIN` 指向有效的 `airhand-server` 可执行文件（或与 `airhand-web` 同目录存在 `airhand-server`）时，
//! 网页控制台的「设置 → 服务器」会展示「本机启用为中继」开关以及外部域名/IP 与端口配置块。

use std::fs::{self, File};
use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::{info, warn};

use crate::settings::WebSettings;

const DEFAULT_RELAY_PORT: u16 = 4433;
const DEFAULT_MAX_SESSIONS: usize = 4;
const DEFAULT_MAX_FILE_SIZE: &str = "50MiB";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalRelayConfig {
    pub enabled: bool,
    pub external_host: String,
    pub port: u16,
    #[serde(default = "default_max_sessions")]
    pub max_sessions: usize,
    #[serde(default = "default_max_file_size")]
    pub max_file_size: String,
}

fn default_max_sessions() -> usize {
    DEFAULT_MAX_SESSIONS
}

fn default_max_file_size() -> String {
    DEFAULT_MAX_FILE_SIZE.to_string()
}

impl Default for LocalRelayConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            external_host: String::new(),
            port: DEFAULT_RELAY_PORT,
            max_sessions: DEFAULT_MAX_SESSIONS,
            max_file_size: DEFAULT_MAX_FILE_SIZE.to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalRelayStatusDto {
    pub available: bool,
    pub enabled: bool,
    pub running: bool,
    pub external_host: String,
    pub port: u16,
    pub max_sessions: usize,
    pub max_file_size: String,
    pub fingerprint: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateLocalRelayReq {
    pub enabled: bool,
    #[serde(default)]
    pub external_host: String,
    pub port: u16,
    #[serde(default)]
    pub max_sessions: Option<usize>,
    #[serde(default)]
    pub max_file_size: Option<String>,
    /// 是否同时把当前网页控制台的服务器连接切到本机中继（127.0.0.1:port + 本机证书指纹）
    #[serde(default)]
    pub use_in_console: Option<bool>,
}

struct Inner {
    config: LocalRelayConfig,
    child: Option<Child>,
    active_port: Option<u16>,
    last_error: Option<String>,
}

pub struct LocalRelay {
    bin_path: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    inner: Mutex<Inner>,
}

/// 规范化外部域名或 IP：支持留空、域名、IPv4、`[IPv6]` 或裸 IPv6；若用户粘贴了协议头或 `:port` 则自动剥离主机部分。
pub fn normalize_external_host(raw: &str) -> Result<String> {
    let mut s = raw.trim();
    if s.is_empty() {
        return Ok(String::new());
    }
    for prefix in ["https://", "http://", "quic://", "udp://"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest;
            break;
        }
    }
    if let Some((before_slash, _)) = s.split_once('/') {
        s = before_slash.trim();
    }
    if s.starts_with('[') {
        // [2001:db8::1] 或 [2001:db8::1]:4433
        let Some(end) = s.find(']') else {
            bail!("invalid IPv6 address: missing closing bracket ']'");
        };
        let inside = &s[1..end];
        ensure!(!inside.is_empty(), "empty IPv6 address");
        let after = &s[end + 1..];
        ensure!(
            after.is_empty()
                || (after.starts_with(':') && after[1..].chars().all(|c| c.is_ascii_digit())),
            "invalid external host format"
        );
        s = inside;
    } else if s.matches(':').count() == 1
        && let Some((h, p)) = s.rsplit_once(':')
        && !h.is_empty()
        && !p.is_empty()
        && p.chars().all(|c| c.is_ascii_digit())
    {
        // 用户输入了 domain:4433，提取主机部分
        s = h;
    }

    ensure!(
        !s.is_empty()
            && s.len() <= 253
            && !s
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '?' | '#' | '@')),
        "invalid external domain or IP"
    );
    Ok(s.to_string())
}

fn read_cert_fingerprint(cert_path: &Path) -> Option<String> {
    if !cert_path.is_file() {
        return None;
    }
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert_path)
        .ok()?
        .collect::<std::result::Result<_, _>>()
        .ok()?;
    let first = chain.first()?;
    Some(
        Sha256::digest(first.as_ref())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            let _ = chars.next();
            for ch in chars.by_ref() {
                if ch.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn tail_last_error(log_path: &Path) -> Option<String> {
    let text = fs::read_to_string(log_path).ok()?;
    text.lines()
        .rev()
        .map(|l| strip_ansi(l).trim().to_string())
        .find(|l| !l.is_empty())
}

fn discover_relay_bin(explicit: Option<&str>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
        warn!(
            "AIRHAND_RELAY_BIN is set to {}, but the file does not exist",
            pb.display()
        );
        return None;
    }
    let sibling = std::env::current_exe()
        .ok()?
        .parent()?
        .join(if cfg!(windows) {
            "airhand-server.exe"
        } else {
            "airhand-server"
        });
    sibling.is_file().then_some(sibling)
}

fn relay_listen_addr(port: u16) -> String {
    if airhand_link::udp::bind((Ipv6Addr::UNSPECIFIED, 0).into(), true).is_ok() {
        format!("[::]:{port}")
    } else {
        format!("0.0.0.0:{port}")
    }
}

impl LocalRelay {
    pub fn init(
        explicit_bin: Option<&str>,
        data_dir: Option<PathBuf>,
        init_enabled: Option<bool>,
        init_port: Option<u16>,
        init_external_host: Option<String>,
        settings: &WebSettings,
    ) -> Arc<Self> {
        let bin_path = discover_relay_bin(explicit_bin);
        let data_dir = if bin_path.is_some() {
            Some(data_dir.unwrap_or_else(|| std::env::temp_dir().join("airhand-web-local-relay")))
        } else {
            None
        };

        let mut cfg = LocalRelayConfig::default();
        if let Some(en) = init_enabled {
            cfg.enabled = en;
        }
        if let Some(port) = init_port
            && (1024..=65535).contains(&port)
        {
            cfg.port = port;
        }
        if let Some(host) = init_external_host
            && let Ok(norm) = normalize_external_host(&host)
        {
            cfg.external_host = norm;
        }

        let mut has_saved_cfg = false;
        if let Some(dir) = &data_dir {
            let cfg_file = dir.join("relay-config.json");
            if cfg_file.is_file()
                && let Ok(text) = fs::read_to_string(&cfg_file)
                && let Ok(mut saved) = serde_json::from_str::<LocalRelayConfig>(&text)
            {
                if !(1024..=65535).contains(&saved.port) {
                    saved.port = DEFAULT_RELAY_PORT;
                }
                saved.max_sessions = saved.max_sessions.clamp(1, 128);
                if saved.max_file_size.trim().is_empty() {
                    saved.max_file_size = DEFAULT_MAX_FILE_SIZE.to_string();
                }
                if let Ok(norm) = normalize_external_host(&saved.external_host) {
                    saved.external_host = norm;
                }
                cfg = saved;
                has_saved_cfg = true;
            }
        }

        let this = Arc::new(Self {
            bin_path,
            data_dir,
            inner: Mutex::new(Inner {
                config: cfg.clone(),
                child: None,
                active_port: None,
                last_error: None,
            }),
        });

        if this.is_available() {
            if !has_saved_cfg {
                let _ = this.save_config(&cfg);
            }
            if cfg.enabled {
                if let Err(e) = this.ensure_started_sync() {
                    warn!("failed to start integrated local relay at boot: {e:#}");
                } else if settings.is_using_loopback_relay()
                    && let Some(fp) = this.cert_fingerprint()
                {
                    let _ = settings.set_server_config(&format!("127.0.0.1:{}", cfg.port), &fp);
                }
            }
        }

        this
    }

    pub fn is_available(&self) -> bool {
        self.bin_path.is_some() && self.data_dir.is_some()
    }

    fn cert_path(&self) -> Option<PathBuf> {
        Some(self.data_dir.as_ref()?.join("cert.pem"))
    }

    fn cert_fingerprint(&self) -> Option<String> {
        read_cert_fingerprint(&self.cert_path()?)
    }

    fn save_config(&self, cfg: &LocalRelayConfig) -> Result<()> {
        let Some(dir) = &self.data_dir else {
            return Ok(());
        };
        fs::create_dir_all(dir)
            .with_context(|| format!("can't create relay dir {}", dir.display()))?;
        let path = dir.join("relay-config.json");
        let tmp = dir.join("relay-config.json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(cfg)?)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn status(&self) -> LocalRelayStatusDto {
        if !self.is_available() {
            return LocalRelayStatusDto {
                available: false,
                enabled: false,
                running: false,
                external_host: String::new(),
                port: DEFAULT_RELAY_PORT,
                max_sessions: DEFAULT_MAX_SESSIONS,
                max_file_size: DEFAULT_MAX_FILE_SIZE.to_string(),
                fingerprint: None,
                error: None,
            };
        }

        let mut inner = self.inner.lock().unwrap();
        let mut running = false;
        if let Some(child) = inner.child.as_mut() {
            match child.try_wait() {
                Ok(None) => running = true,
                Ok(Some(code)) => {
                    inner.child = None;
                    inner.active_port = None;
                    if inner.config.enabled && inner.last_error.is_none() {
                        let detail = self
                            .data_dir
                            .as_ref()
                            .and_then(|d| tail_last_error(&d.join("relay.log")))
                            .unwrap_or_else(|| format!("process exited with {code}"));
                        inner.last_error = Some(detail);
                    }
                }
                Err(e) => {
                    inner.child = None;
                    inner.active_port = None;
                    inner.last_error = Some(e.to_string());
                }
            }
        }

        LocalRelayStatusDto {
            available: true,
            enabled: inner.config.enabled,
            running,
            external_host: inner.config.external_host.clone(),
            port: inner.config.port,
            max_sessions: inner.config.max_sessions,
            max_file_size: inner.config.max_file_size.clone(),
            fingerprint: self.cert_fingerprint(),
            error: inner.last_error.clone(),
        }
    }

    fn stop_locked(inner: &mut Inner) {
        let Some(mut child) = inner.child.take() else {
            inner.active_port = None;
            return;
        };
        inner.active_port = None;
        let pid = child.id();
        info!(pid, "stopping integrated local relay server");
        #[cfg(unix)]
        {
            let _ = Command::new("kill")
                .args(["-s", "TERM", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(80));
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    fn ensure_started_sync(&self) -> Result<()> {
        let bin = self.bin_path.as_ref().context("local relay binary unavailable")?;
        let dir = self.data_dir.as_ref().context("local relay data dir unavailable")?;
        fs::create_dir_all(dir)
            .with_context(|| format!("can't create relay dir {}", dir.display()))?;

        let log_path = dir.join("relay.log");
        let cert_path = dir.join("cert.pem");
        let key_path = dir.join("key.pem");
        let db_path = dir.join("airhand.db");

        let cfg = {
            let mut inner = self.inner.lock().unwrap();
            if let Some(child) = inner.child.as_mut()
                && matches!(child.try_wait(), Ok(None))
                && inner.active_port == Some(inner.config.port)
            {
                return Ok(());
            }
            Self::stop_locked(&mut inner);
            inner.config.clone()
        };

        let mut sans = Vec::new();
        if !cfg.external_host.is_empty()
            && cfg
                .external_host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
        {
            sans.push(cfg.external_host.clone());
        }
        sans.push("airhand".to_string());
        sans.push("localhost".to_string());

        let log_out = File::options()
            .create(true)
            .append(true)
            .open(&log_path)
            .with_context(|| format!("can't open {}", log_path.display()))?;
        let log_err = log_out.try_clone()?;

        let listen_addr = relay_listen_addr(cfg.port);
        info!(
            listen = %listen_addr,
            external_host = %cfg.external_host,
            "starting integrated local relay server"
        );
        let mut child = Command::new(bin)
            .env("NO_COLOR", "1")
            .env("AIRHAND_LISTEN", listen_addr)
            .env("AIRHAND_CERT", &cert_path)
            .env("AIRHAND_KEY", &key_path)
            .env("AIRHAND_DB", &db_path)
            .env("AIRHAND_CERT_NAMES", sans.join(","))
            .env("AIRHAND_MAX_SESSIONS", cfg.max_sessions.to_string())
            .env("AIRHAND_MAX_FILE_SIZE", &cfg.max_file_size)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_out))
            .stderr(Stdio::from(log_err))
            .spawn()
            .with_context(|| format!("failed to spawn {}", bin.display()))?;

        // 等待证书就绪并确认 UDP 端口绑定成功（未立即退出）
        let start = Instant::now();
        let mut saw_cert_at: Option<Instant> = None;
        while start.elapsed() < Duration::from_secs(3) {
            if let Some(status) = child.try_wait()? {
                let detail = tail_last_error(&log_path)
                    .unwrap_or_else(|| format!("airhand-server exited with {status}"));
                let mut inner = self.inner.lock().unwrap();
                inner.last_error = Some(detail.clone());
                bail!("{detail}");
            }
            if cert_path.is_file() {
                let since = *saw_cert_at.get_or_insert_with(Instant::now);
                if since.elapsed() >= Duration::from_millis(250) {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(80));
        }

        let mut inner = self.inner.lock().unwrap();
        inner.active_port = Some(cfg.port);
        inner.last_error = None;
        inner.child = Some(child);
        Ok(())
    }

    pub fn apply(
        &self,
        req: UpdateLocalRelayReq,
        settings: &WebSettings,
    ) -> Result<LocalRelayStatusDto> {
        ensure!(self.is_available(), "local relay is not available in this deployment");
        ensure!(
            (1024..=65535).contains(&req.port),
            "UDP port must be between 1024 and 65535"
        );
        let external_host = normalize_external_host(&req.external_host)?;

        let (was_enabled, need_restart) = {
            let mut inner = self.inner.lock().unwrap();
            let was_enabled = inner.config.enabled;
            let max_sessions = req
                .max_sessions
                .unwrap_or(inner.config.max_sessions)
                .clamp(1, 128);
            let max_file_size = req
                .max_file_size
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&inner.config.max_file_size)
                .to_string();

            let running = inner
                .child
                .as_mut()
                .is_some_and(|c| matches!(c.try_wait(), Ok(None)));
            let params_changed = inner.config.port != req.port
                || inner.config.max_sessions != max_sessions
                || inner.config.max_file_size != max_file_size;

            inner.config.enabled = req.enabled;
            inner.config.external_host = external_host;
            inner.config.port = req.port;
            inner.config.max_sessions = max_sessions;
            inner.config.max_file_size = max_file_size;
            inner.last_error = None;

            self.save_config(&inner.config)?;

            if !req.enabled {
                Self::stop_locked(&mut inner);
                (was_enabled, false)
            } else {
                if params_changed && running {
                    Self::stop_locked(&mut inner);
                }
                (was_enabled, !running || params_changed)
            }
        };

        if req.enabled && need_restart {
            let _ = self.ensure_started_sync();
        }

        let status = self.status();
        let should_sync_console = req.enabled
            && status.running
            && (req.use_in_console.unwrap_or(false)
                || !was_enabled
                || settings.is_using_loopback_relay());

        if should_sync_console && let Some(fp) = &status.fingerprint {
            let _ = settings.set_server_config(&format!("127.0.0.1:{}", status.port), fp);
        }

        Ok(status)
    }

    pub fn shutdown(&self) {
        if !self.is_available() {
            return;
        }
        let mut inner = self.inner.lock().unwrap();
        Self::stop_locked(&mut inner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_host_normalization() {
        assert_eq!(normalize_external_host("").unwrap(), "");
        assert_eq!(
            normalize_external_host("  relay.skyp.cloud ").unwrap(),
            "relay.skyp.cloud"
        );
        assert_eq!(
            normalize_external_host("https://relay.skyp.cloud:5667/app/x").unwrap(),
            "relay.skyp.cloud"
        );
        assert_eq!(
            normalize_external_host("192.168.89.111:4433").unwrap(),
            "192.168.89.111"
        );
        assert_eq!(
            normalize_external_host("[2001:db8::1]:4433").unwrap(),
            "2001:db8::1"
        );
        assert!(normalize_external_host("bad host").is_err());
    }
}
