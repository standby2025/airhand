//! Airhand 网页控制台：控制端跑在服务器 / 容器 / NAS 里，在浏览器里使用。
//!
//! 浏览器打开这个服务的端口（或经飞牛 fnOS 统一网关 Unix Socket）就是控制台（与桌面版同一套界面，见 `client/src`）。
//! 每个浏览器标签页通过 WebSocket 连到这里，各自有一个独立的控制端（见 [`console`]）：它用 QUIC 连接中转服务器，
//! 把画面原样转给浏览器，由浏览器用 WebCodecs（或 HTTP 下 fMP4 MSE）解码。
//!
//! 当部署环境同时包含 `airhand-server` 二进制（`AIRHAND_RELAY_BIN`）时，还可以在「设置 → 服务器」中一键开启本机中继服务。

mod auth;
mod console;
mod http;
mod identity;
mod relay;
mod settings;
mod tls;
mod trust;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use tracing::{info, warn};

fn env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

fn env_or(key: &str, default: &str) -> String {
    env(key).unwrap_or_else(|| default.to_string())
}

fn env_bool(key: &str) -> Option<bool> {
    parse_bool(&env(key)?)
}

fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct CliArgs {
    listen: Option<String>,
    password: Option<String>,
    name: Option<String>,
    server: Option<String>,
    server_fp: Option<String>,
    local_relay: Option<bool>,
    relay_port: Option<u16>,
    relay_external_host: Option<String>,
    help: bool,
}

impl CliArgs {
    fn parse<I, S>(args: I) -> Result<Self>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut out = Self::default();
        let mut iter = args.into_iter().map(Into::into);
        while let Some(arg) = iter.next() {
            let (flag, inline_val) = match arg.split_once('=') {
                Some((k, v)) if k.starts_with('-') => (k, Some(v.to_string())),
                _ => (arg.as_str(), None),
            };
            let mut next_val = |flag_name: &str| -> Result<String> {
                match inline_val.clone().or_else(|| iter.next()) {
                    Some(v) => Ok(v),
                    None => bail!("{flag_name} requires a value"),
                }
            };
            match flag {
                "-h" | "--help" => out.help = true,
                "-p" | "--password" | "--web-password" | "--airhand-web-password" => {
                    let v = next_val(flag)?;
                    out.password = (!v.trim().is_empty()).then_some(v);
                }
                "-l" | "--listen" | "--web-listen" => {
                    let v = next_val(flag)?;
                    if !v.trim().is_empty() {
                        out.listen = Some(v);
                    }
                }
                "--name" => {
                    let v = next_val(flag)?;
                    if !v.trim().is_empty() {
                        out.name = Some(v);
                    }
                }
                "--server" => {
                    let v = next_val(flag)?;
                    if !v.trim().is_empty() {
                        out.server = Some(v);
                    }
                }
                "--server-fp" => {
                    out.server_fp = Some(next_val(flag)?);
                }
                "--enable-local-relay" => out.local_relay = Some(true),
                "--disable-local-relay" => out.local_relay = Some(false),
                "--local-relay" => {
                    let v = next_val(flag)?;
                    out.local_relay = Some(
                        parse_bool(&v)
                            .with_context(|| format!("invalid boolean for --local-relay: {v}"))?,
                    );
                }
                "--relay-port" => {
                    let v = next_val(flag)?;
                    out.relay_port = Some(
                        v.parse::<u16>()
                            .with_context(|| format!("invalid port for --relay-port: {v}"))?,
                    );
                }
                "--relay-external-host" => {
                    out.relay_external_host = Some(next_val(flag)?);
                }
                other => bail!("unknown argument: {other} (try --help)"),
            }
        }
        Ok(out)
    }

    fn print_usage() {
        println!(
            "Usage: airhand-web [options]\n\n\
             Options:\n  \
               -l, --listen <ADDR>                HTTP/HTTPS TCP listen address (env: AIRHAND_WEB_LISTEN, default: 0.0.0.0:8080)\n  \
               -p, --password <PASSWORD>          Web console access password (env: AIRHAND_WEB_PASSWORD)\n      \
                   --airhand-web-password <PWD>   Alias for --password\n      \
                   --name <NAME>                  Controller display name (env: AIRHAND_NAME)\n      \
                   --server <HOST:PORT>           Default relay server address (env: AIRHAND_SERVER)\n      \
                   --server-fp <SHA256_HEX>       Default relay certificate fingerprint (env: AIRHAND_SERVER_FP)\n      \
                   --enable-local-relay           Enable integrated local relay by default (env: AIRHAND_RELAY_INIT_ENABLED=true)\n      \
                   --disable-local-relay          Disable integrated local relay on first boot\n      \
                   --local-relay <true|false>     Set initial local relay state\n      \
                   --relay-port <PORT>            Initial local relay UDP port (env: AIRHAND_RELAY_PORT, default: 4433)\n      \
                   --relay-external-host <HOST>   Initial local relay external domain/IP (env: AIRHAND_RELAY_EXTERNAL_HOST)\n  \
               -h, --help                         Print this help message"
        );
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = CliArgs::parse(std::env::args().skip(1))?;
    if cli.help {
        CliArgs::print_usage();
        return Ok(());
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,quinn=warn,quinn_proto=warn".into()),
        )
        .init();

    let default_server = cli
        .server
        .unwrap_or_else(|| env_or("AIRHAND_SERVER", "127.0.0.1:4433"));
    let default_fingerprint = cli
        .server_fp
        .or_else(|| env("AIRHAND_SERVER_FP"))
        .unwrap_or_default();
    let name = cli
        .name
        .unwrap_or_else(|| env_or("AIRHAND_NAME", "Airhand Web"));
    let os = format!("{} (web console)", std::env::consts::OS);

    let cert_env = env("AIRHAND_WEB_CERT");
    let state_dir = settings::default_state_dir(
        cert_env.as_deref(),
        env("AIRHAND_WEB_STATE_DIR").as_deref(),
    );

    let trust_file = env("AIRHAND_SERVER_TRUST")
        .map(PathBuf::from)
        .or_else(|| state_dir.as_ref().map(|d| d.join("server-trust.txt")));

    let trust = match trust_file {
        Some(path) => {
            if default_fingerprint.is_empty() {
                info!(
                    "AIRHAND_SERVER_FP is not set: the relay server's certificate is remembered on the first connection ({}) and a different one is refused later",
                    path.display()
                );
            }
            Arc::new(trust::FileTrust::new(path))
        }
        None => {
            if default_fingerprint.is_empty() {
                warn!(
                    "AIRHAND_SERVER_FP is not set: the relay server's certificate is remembered on the first connection, but only until restart"
                );
            }
            Arc::new(trust::FileTrust::memory())
        }
    };

    let web_settings = settings::WebSettings::new(
        default_server,
        default_fingerprint,
        name,
        os,
        state_dir.clone(),
        trust,
    )?;

    let relay_dir = env("AIRHAND_RELAY_DIR")
        .map(PathBuf::from)
        .or_else(|| state_dir.as_ref().map(|d| d.join("relay")));
    let init_relay_enabled = cli
        .local_relay
        .or_else(|| env_bool("AIRHAND_RELAY_INIT_ENABLED"));
    let init_relay_port = cli
        .relay_port
        .or_else(|| env("AIRHAND_RELAY_PORT").and_then(|v| v.parse::<u16>().ok()));
    let init_relay_host = cli
        .relay_external_host
        .or_else(|| env("AIRHAND_RELAY_EXTERNAL_HOST"));
    let local_relay = relay::LocalRelay::init(
        env("AIRHAND_RELAY_BIN").as_deref(),
        relay_dir,
        init_relay_enabled,
        init_relay_port,
        init_relay_host,
        &web_settings,
    );

    let listen_env = cli
        .listen
        .unwrap_or_else(|| env_or("AIRHAND_WEB_LISTEN", "0.0.0.0:8080"));
    let tcp_listen: Option<SocketAddr> = if listen_env.eq_ignore_ascii_case("off")
        || listen_env.eq_ignore_ascii_case("none")
    {
        None
    } else {
        Some(listen_env.parse().context("invalid AIRHAND_WEB_LISTEN")?)
    };
    let unix_socket_path = env("AIRHAND_WEB_SOCKET").map(PathBuf::from);
    ensure!(
        tcp_listen.is_some() || unix_socket_path.is_some(),
        "at least one of AIRHAND_WEB_LISTEN or AIRHAND_WEB_SOCKET must be configured"
    );

    let root = PathBuf::from(env_or("AIRHAND_WEB_ROOT", "../client/dist"));
    ensure!(
        root.join("index.html").is_file(),
        "the console isn't built: {} has no index.html (run `npm run build` in client/, or set AIRHAND_WEB_ROOT)",
        root.display()
    );

    let names: Vec<String> = env_or("AIRHAND_WEB_CERT_NAMES", "localhost")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let tls = match (env("AIRHAND_WEB_CERT"), env("AIRHAND_WEB_KEY")) {
        (Some(cert), Some(key)) => {
            tls::load_or_generate(Path::new(&cert), Path::new(&key), &names)?
        }
        (None, None) => tls::generate(&names)?,
        _ => bail!("set both AIRHAND_WEB_CERT and AIRHAND_WEB_KEY, or neither"),
    };
    info!("HTTPS certificate SHA-256 fingerprint: {}", tls.fingerprint);

    let password = cli.password.or_else(|| env("AIRHAND_WEB_PASSWORD"));
    if password.is_none() {
        info!(
            "AIRHAND_WEB_PASSWORD / --password is not set: anyone who can reach this port can use the console (a control code is still needed for each computer)"
        );
    }
    let identity_file = env("AIRHAND_WEB_IDENTITY")
        .map(PathBuf::from)
        .or_else(|| state_dir.as_ref().map(|d| d.join("controller-key.txt")));

    let tcp_listener = match tcp_listen {
        Some(addr) => Some(
            tokio::net::TcpListener::bind(addr)
                .await
                .with_context(|| format!("can't listen on {addr}"))?,
        ),
        None => None,
    };
    let https_port = match &tcp_listener {
        Some(l) => Some(l.local_addr()?.port()),
        None => None,
    };

    let allow_sameorigin_frame = unix_socket_path.is_some()
        || env_bool("AIRHAND_WEB_ALLOW_SAMEORIGIN_FRAME").unwrap_or(false);

    let gateway_prefix = http::normalize_prefix(env("AIRHAND_WEB_PREFIX").as_deref());
    let prefix_arc: Option<Arc<str>> = gateway_prefix.as_deref().map(Arc::from);

    let app = Arc::new(http::App {
        settings: web_settings,
        relay: local_relay.clone(),
        auth: password.map(auth::Auth::new),
        identity: identity::load(identity_file.as_deref()),
        https_port,
        gateway_prefix: gateway_prefix.clone(),
        allow_sameorigin_frame,
    });

    let router = http::router(app.clone(), &root);

    let active_link = app.settings.link();
    if let Some(l) = &tcp_listener {
        let addr = l.local_addr()?;
        info!(
            relay = %active_link.server,
            pinned = active_link.pinned(),
            "Airhand web console listening on {addr} (HTTP and HTTPS on the same port). Open http://localhost:{port} on this computer, or http(s)://<this computer's address>:{port} from other computers",
            port = addr.port(),
        );
    }

    #[cfg(unix)]
    let unix_listener = if let Some(sock_path) = &unix_socket_path {
        if sock_path.exists() {
            let _ = std::fs::remove_file(sock_path);
        }
        if let Some(parent) = sock_path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        let listener = tokio::net::UnixListener::bind(sock_path)
            .with_context(|| format!("can't bind unix socket {}", sock_path.display()))?;
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(sock_path, std::fs::Permissions::from_mode(0o666));
        info!(
            socket = %sock_path.display(),
            prefix = gateway_prefix.as_deref().unwrap_or("/"),
            "Airhand web console listening on Unix socket"
        );
        Some(listener)
    } else {
        None
    };

    #[cfg(unix)]
    match (tcp_listener, unix_listener) {
        (Some(tcp), Some(unix)) => {
            let (stop_tx, mut stop_rx_a) = tokio::sync::watch::channel(false);
            let mut stop_rx_b = stop_tx.subscribe();
            tokio::spawn(async move {
                shutdown_signal().await;
                let _ = stop_tx.send(true);
            });
            tokio::join!(
                http::serve(
                    tcp,
                    router.clone(),
                    tls.acceptor,
                    prefix_arc.clone(),
                    async move {
                        let _ = stop_rx_a.wait_for(|v| *v).await;
                    }
                ),
                http::serve_unix(unix, router, prefix_arc, async move {
                    let _ = stop_rx_b.wait_for(|v| *v).await;
                }),
            );
        }
        (Some(tcp), None) => {
            http::serve(tcp, router, tls.acceptor, prefix_arc, shutdown_signal()).await;
        }
        (None, Some(unix)) => {
            http::serve_unix(unix, router, prefix_arc, shutdown_signal()).await;
        }
        (None, None) => unreachable!(),
    }

    #[cfg(not(unix))]
    if let Some(tcp) = tcp_listener {
        http::serve(tcp, router, tls.acceptor, prefix_arc, shutdown_signal()).await;
    }

    info!("shutting down…");
    local_relay.shutdown();
    if let Some(sock_path) = &unix_socket_path {
        let _ = std::fs::remove_file(sock_path);
    }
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

    #[test]
    fn cli_args_parsing() {
        let parsed = CliArgs::parse([
            "--listen",
            "0.0.0.0:4433",
            "--airhand-web-password=my-secret",
            "--enable-local-relay",
            "--relay-port=4433",
            "--name",
            "Airhand (fnOS)",
        ])
        .unwrap();
        assert_eq!(parsed.listen.as_deref(), Some("0.0.0.0:4433"));
        assert_eq!(parsed.password.as_deref(), Some("my-secret"));
        assert_eq!(parsed.local_relay, Some(true));
        assert_eq!(parsed.relay_port, Some(4433));
        assert_eq!(parsed.name.as_deref(), Some("Airhand (fnOS)"));

        // 空密码视为不设密码
        let empty_pwd = CliArgs::parse(["--password", "   "]).unwrap();
        assert_eq!(empty_pwd.password, None);

        let disabled = CliArgs::parse(["--local-relay=false"]).unwrap();
        assert_eq!(disabled.local_relay, Some(false));
    }
}
