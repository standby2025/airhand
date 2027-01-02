//! Airhand 网页控制台：控制端跑在服务器 / 容器里，在浏览器里使用。
//!
//! 浏览器打开这个服务的端口就是网页控制台（见 `web/ui/src`）。每个标签页通过 WebSocket
//! 连到这里（见 [`console`]），各自有一个独立的控制端（见 [`protocol`]）：它用 QUIC 连接中转服务器或指定的局域网设备，
//! 把画面原样转给浏览器解码。
//!
//! 环境变量：
//! * `AIRHAND_SERVER`          中转服务器地址 `host:port`，默认 `127.0.0.1:4433`；`lan` 表示只允许局域网直连
//! * `AIRHAND_WEB_LAN_ALLOW`   服务端允许直连的私网 `IP:端口`（IPv6 写 `[地址]:端口`），逗号分隔，默认禁用
//! * `AIRHAND_SERVER_FP`       中转服务器的证书指纹（服务器日志里打印的那个）；不设置则第一次连上时记下服务器的指纹，
//!   之后只认它（见 [`trust`]）
//! * `AIRHAND_WEB_DATA_DIR`    可选的网页控制台数据目录（绝对路径）。默认是程序旁的 `data/`，仓库内的 Cargo 构建用 `data/web/`
//! * `AIRHAND_SERVER_TRUST`    没有设置 `AIRHAND_SERVER_FP` 时，记下的指纹存在这个文件里。默认数据目录里的 `server-trust.txt`
//! * `AIRHAND_WEB_IDENTITY`    网页控制台的端到端加密身份（见 [`identity`]）。默认数据目录里的 `controller-key.txt`
//! * `AIRHAND_NAME`            被控端托盘里显示的控制端名称，默认 `Airhand Web`
//! * `AIRHAND_WEB_LISTEN`      监听地址（TCP），默认 `0.0.0.0:8080`。同一个端口同时支持 HTTP 和 HTTPS
//! * `AIRHAND_WEB_PASSWORD`    访问密码（浏览器弹出登录框，用户名随意）；不设置则不需要密码
//! * `AIRHAND_WEB_CERT` / `AIRHAND_WEB_KEY`
//!   HTTPS 证书和私钥（PEM）。默认数据目录里的 `cert.pem` 和 `key.pem`，都不存在时生成并保存自签名证书
//! * `AIRHAND_WEB_CERT_NAMES`  自动生成证书时写入的域名 / IP，逗号分隔，默认 `localhost`
//! * `AIRHAND_WEB_ROOT`        控制台网页所在的目录（`web/ui/` 里 `npm run build` 的输出），默认 `ui/dist`
//!   （在 `web/` 里 `cargo run` 时正好是它；Docker 镜像里另有设置）。这里只能放静态文件，不能放数据文件或链接
//! * `RUST_LOG`                日志级别，默认 `info`

mod auth;
mod console;
mod http;
mod identity;
mod lan;
mod protocol;
mod tls;
mod trust;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use airhand_link::LinkConfig;
use airhand_paths::{Service, is_link};
use anyhow::{Context, Result, ensure};
use same_file::Handle;
use tracing::info;

fn env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

fn env_or(key: &str, default: &str) -> String {
    env(key).unwrap_or_else(|| default.to_string())
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.to_string_lossy().trim().is_empty())
        .map(PathBuf::from)
}

fn present(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("can't inspect {}", path.display())),
    }
}

#[derive(Debug)]
struct WebFiles {
    cert: PathBuf,
    key: PathBuf,
    identity: PathBuf,
    trust: Option<PathBuf>,
}

fn data_paths(www: &Path, pinned: bool) -> Result<WebFiles> {
    let overrides = [
        "AIRHAND_WEB_CERT",
        "AIRHAND_WEB_KEY",
        "AIRHAND_WEB_IDENTITY",
        "AIRHAND_SERVER_TRUST",
    ]
    .map(env_path);
    let base = (overrides[..3].iter().any(Option::is_none) || (!pinned && overrides[3].is_none()))
        .then(|| Service::Web.paths())
        .transpose()?;
    let files = match &base {
        Some(base) => web_files(&base.root, overrides, pinned)?,
        None => web_files(Path::new(""), overrides, pinned)?,
    };
    check_public_root(www, &files)?;
    if let Some(base) = base {
        base.prepare()?;
    }
    #[cfg(unix)]
    for file in [&files.key, &files.identity] {
        use std::os::unix::fs::MetadataExt;
        if file.metadata().is_ok_and(|meta| meta.mode() & 0o044 != 0) {
            tracing::warn!(
                "private console file is readable by other users: {}",
                file.display()
            );
        }
    }
    Ok(files)
}

fn web_files(
    root: &Path,
    [cert, key, identity, trust]: [Option<PathBuf>; 4],
    pinned: bool,
) -> Result<WebFiles> {
    if !root.as_os_str().is_empty() {
        ensure!(
            !present(&root.join("airhand.db"))?,
            "found relay data in {}; choose a separate AIRHAND_WEB_DATA_DIR",
            root.display()
        );
    }
    Ok(WebFiles {
        cert: cert.unwrap_or_else(|| root.join("cert.pem")),
        key: key.unwrap_or_else(|| root.join("key.pem")),
        identity: identity.unwrap_or_else(|| root.join("controller-key.txt")),
        trust: trust.or_else(|| (!pinned).then(|| root.join("server-trust.txt"))),
    })
}

/// ServeDir 会跟随链接。先检查数据文件（尚不存在时检查最近的已有祖先），
/// 再排除静态资源树中的链接及已有数据文件的硬链接。全部通过后才能创建任何私密文件。
fn check_public_root(www: &Path, files: &WebFiles) -> Result<()> {
    let mut destinations = Vec::new();
    let mut existing = Vec::new();
    for file in [&files.cert, &files.key, &files.identity]
        .into_iter()
        .chain(&files.trust)
    {
        let path = std::path::absolute(file)?;
        let mut ancestor = path.as_path();
        while !present(ancestor)? {
            ensure!(
                ancestor.file_name().is_some(),
                "can't safely resolve {}",
                file.display()
            );
            ancestor = ancestor.parent().context("missing parent directory")?;
        }
        let mut resolved = ancestor
            .canonicalize()
            .with_context(|| format!("can't resolve {}", ancestor.display()))?;
        ensure!(
            !resolved.starts_with(www),
            "{} must be outside AIRHAND_WEB_ROOT ({})",
            file.display(),
            www.display()
        );
        if ancestor == path {
            ensure!(resolved.is_file(), "not a file: {}", file.display());
        } else {
            ensure!(resolved.is_dir(), "not a directory: {}", ancestor.display());
            resolved.push(path.strip_prefix(ancestor)?);
        }
        ensure!(
            !destinations.contains(&resolved),
            "console data paths must be distinct: {}",
            file.display()
        );
        destinations.push(resolved);
        existing.push(Handle::from_path(ancestor)?);
    }
    for entry in walkdir::WalkDir::new(www) {
        let entry = entry?;
        let meta = entry.metadata()?;
        ensure!(
            !is_link(&meta) && (meta.is_dir() || meta.is_file()),
            "AIRHAND_WEB_ROOT must contain only static files and directories, not links: {}",
            entry.path().display()
        );
        ensure!(
            !existing.contains(&Handle::from_path(entry.path())?),
            "AIRHAND_WEB_ROOT exposes private data through {}",
            entry.path().display()
        );
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,quinn=warn,quinn_proto=warn".into()),
        )
        .init();

    let server = env_or("AIRHAND_SERVER", "127.0.0.1:4433");
    let fingerprint = env("AIRHAND_SERVER_FP").unwrap_or_default();
    let name = env_or("AIRHAND_NAME", "Airhand Web");
    let os = format!("{} (web console)", std::env::consts::OS);
    let lan = lan::LanAllow::parse(&env_or("AIRHAND_WEB_LAN_ALLOW", ""))
        .context("invalid AIRHAND_WEB_LAN_ALLOW")?;
    let mut link = if server.trim() == airhand_link::lan::NAMESPACE {
        ensure!(
            !lan.targets().is_empty(),
            "AIRHAND_SERVER=lan requires AIRHAND_WEB_LAN_ALLOW"
        );
        LinkConfig::lan(airhand_link::lan::DEFAULT_PORT, name, os)
    } else {
        LinkConfig::new(server.trim(), &fingerprint, name, os)
            .context("invalid AIRHAND_SERVER or AIRHAND_SERVER_FP")?
    };

    let listen: SocketAddr = env_or("AIRHAND_WEB_LISTEN", "0.0.0.0:8080")
        .parse()
        .context("invalid AIRHAND_WEB_LISTEN")?;
    let root = env_path("AIRHAND_WEB_ROOT").unwrap_or_else(|| PathBuf::from("ui/dist"));
    ensure!(
        root.join("index.html").is_file(),
        "the console isn't built: {} has no index.html (run `npm run build` in web/ui/, or set AIRHAND_WEB_ROOT)",
        root.display()
    );
    let root = root
        .canonicalize()
        .context("can't resolve AIRHAND_WEB_ROOT")?;
    let needs_trust = !link.is_lan() && !link.pinned();
    let files = data_paths(&root, !needs_trust)?;
    if needs_trust {
        let path = files.trust.context("missing relay trust path")?;
        info!(
            "AIRHAND_SERVER_FP is not set: the relay server's certificate is remembered on the first connection ({}) and a different one is refused later",
            path.display()
        );
        link = link.with_store(Arc::new(trust::FileTrust::new(path)?));
    }

    let names: Vec<String> = env_or("AIRHAND_WEB_CERT_NAMES", "localhost")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let tls = tls::load_or_generate(&files.cert, &files.key, &names)?;
    info!("HTTPS certificate SHA-256 fingerprint: {}", tls.fingerprint);

    let password = env("AIRHAND_WEB_PASSWORD");
    if password.is_none() {
        tracing::warn!(
            "AIRHAND_WEB_PASSWORD is not set: anyone who can reach this port can use the console, including configured LAN targets and paired devices"
        );
    }
    let app = Arc::new(http::App {
        link: Arc::new(link),
        lan: Arc::new(lan),
        auth: password.map(auth::Auth::new),
        identity: identity::load(&files.identity)?,
    });
    let router = http::router(app.clone(), &root);
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("can't listen on {listen}"))?;
    info!(
        relay = %app.link.server,
        pinned = app.link.pinned(),
        lan_targets = app.lan.targets().len(),
        "Airhand web console listening on {listen} (HTTP and HTTPS on the same port). Open http://localhost:{port} on this computer, or https://<this computer's address>:{port} from other computers",
        port = listen.port(),
    );

    http::serve(listener, router, tls.acceptor, shutdown_signal()).await;
    info!("shutting down…");
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("signal");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = term.recv() => {},
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults(root: &Path) -> WebFiles {
        web_files(root, [None, None, None, None], false).unwrap()
    }

    #[test]
    fn web_files_persist_independently_of_the_https_certificate() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data/web");
        let custom = dir.path().join("custom.pem");
        let identity = dir.path().join("controller-key.txt");
        std::fs::write(&identity, b"other identity").unwrap();
        let files = web_files(&root, [Some(custom.clone()), None, None, None], false).unwrap();
        assert_eq!(files.cert, custom);
        assert_eq!(files.key, root.join("key.pem"));
        assert_eq!(files.identity, root.join("controller-key.txt"));
        assert_eq!(files.trust.unwrap(), root.join("server-trust.txt"));
        let explicit = web_files(
            &root,
            [Some(custom), None, Some(identity.clone()), None],
            true,
        )
        .unwrap();
        assert_eq!(explicit.identity, identity);
        assert!(explicit.trust.is_none());
        assert!(!root.exists());
    }

    #[test]
    fn web_console_rejects_shared_relay_data() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("airhand.db"), b"relay").unwrap();
        assert!(web_files(dir.path(), [None, None, None, None], false).is_err());
    }

    #[test]
    fn no_secret_can_be_created_under_the_public_root() {
        let dir = tempfile::tempdir().unwrap();
        let www = dir.path().join("public");
        std::fs::create_dir(&www).unwrap();
        let www = www.canonicalize().unwrap();
        let private = dir.path().join("data/web");
        let files = defaults(&private);
        check_public_root(&www, &files).unwrap();
        assert!(check_public_root(&www, &defaults(&www.join("missing/data"))).is_err());
        for i in 0..4 {
            let mut paths = [None, None, None, None];
            paths[i] = Some(dir.path().join("public/../public/file"));
            let files = web_files(&private, paths, false).unwrap();
            assert!(check_public_root(&www, &files).is_err());
        }
        assert!(!www.join("missing").exists());
        assert!(!private.exists());
    }

    #[test]
    fn hard_link_to_an_existing_secret_is_not_static_content() {
        let dir = tempfile::tempdir().unwrap();
        let www = dir.path().join("public");
        std::fs::create_dir(&www).unwrap();
        let files = defaults(dir.path());
        std::fs::write(&files.identity, b"fake").unwrap();
        std::fs::hard_link(&files.identity, www.join("image")).unwrap();
        assert!(check_public_root(&www.canonicalize().unwrap(), &files).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn neither_data_nor_public_links_can_cross_the_http_boundary() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let www = dir.path().join("public");
        std::fs::create_dir(&www).unwrap();
        let www = www.canonicalize().unwrap();
        let alias = dir.path().join("alias");
        symlink(&www, &alias).unwrap();
        assert!(check_public_root(&www, &defaults(&alias.join("new"))).is_err());
        let private = dir.path().join("private");
        symlink(&private, www.join("download")).unwrap();
        assert!(check_public_root(&www, &defaults(&private)).is_err());
        assert!(!private.exists());
    }
}
