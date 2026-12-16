//! HTTP(S) 与可选 Unix Socket 服务：控制台网页（静态文件）、WebSocket（`/ws`）以及配置/本机中继管理 API（`/api/*`）。
//!
//! 同一个 TCP 端口同时支持 HTTP 和 HTTPS：看连接的第一个字节，是 TLS 握手（0x16）就按 HTTPS 处理。
//! 本机用 `http://localhost:端口`（浏览器把 localhost 当作安全页面），其它电脑用 `https://地址:端口` 或 HTTP 直连；
//! 在飞牛 fnOS 统一网关模式下，同时监听本地 Unix Socket（`AIRHAND_WEB_SOCKET`）和路由前缀（`AIRHAND_WEB_PREFIX`）。

use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Bytes, to_bytes};
use axum::extract::{ConnectInfo, Extension, Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, LOCATION, REFERRER_POLICY,
    X_CONTENT_TYPE_OPTIONS, X_FRAME_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use hyper::body::Incoming;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;
use tower_http::services::ServeDir;
use tracing::{debug, warn};

use crate::auth::{self, Auth};
use crate::console;
use crate::relay::{LocalRelay, UpdateLocalRelayReq};
use crate::settings::{RelayDto, WebSettings};

pub struct App {
    pub settings: Arc<WebSettings>,
    pub relay: Arc<LocalRelay>,
    pub auth: Option<Auth>,
    /// 网页控制台的身份（端到端加密，见 [`crate::identity`]）：所有标签页共用，配对过的电脑靠它认出这个控制台
    pub identity: airhand_link::secure::Identity,
    /// 独立监听的 HTTP/HTTPS 端口（用于在非 HTTPS 网关打开时指引跳转到 HTTPS 端口）
    pub https_port: Option<u16>,
    /// 飞牛统一网关等反向代理的路由前缀（例如 `/app/cloud.skyp.airhand`）
    pub gateway_prefix: Option<String>,
    /// 是否允许同源页面（如飞牛桌面窗口 / App WebView）通过 iframe 嵌入
    pub allow_sameorigin_frame: bool,
}

/// 连接信息（放在请求的 extensions 里）
#[derive(Debug, Clone, Copy)]
pub struct Conn {
    /// 是否是 HTTPS
    pub tls: bool,
    /// 是否来自本地 Unix Socket（例如飞牛统一网关）
    pub unix_socket: bool,
}

/// 保留 v0.4.7 的 `'wasm-unsafe-eval'`（libopus WASM 解码器）并声明 `media-src 'self' blob:`（HTTP fMP4 MSE 音视频流）
const CSP_STRICT: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' blob:; font-src 'self' data:; worker-src 'self' blob:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";
const CSP_SAMEORIGIN_FRAME: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' blob:; font-src 'self' data:; worker-src 'self' blob:; connect-src 'self'; frame-ancestors 'self'; base-uri 'none'; form-action 'none'";

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_JSON_BODY: usize = 256 * 1024;

pub fn normalize_prefix(raw: Option<&str>) -> Option<String> {
    raw.map(|p| format!("/{}", p.trim_matches('/')))
        .filter(|p| p != "/")
}

pub fn router(app: Arc<App>, root: &Path) -> Router {
    let mut r = Router::new()
        .route("/ws", get(console::upgrade))
        .route("/api/web-info", get(get_web_info))
        .route(
            "/api/server-config",
            get(get_server_config).post(post_server_config),
        )
        .route("/api/server-relays", post(post_server_relays))
        .route("/api/devices", get(get_devices).post(post_devices))
        .route(
            "/api/local-relay",
            get(get_local_relay).post(post_local_relay),
        )
        .fallback_service(ServeDir::new(root));

    if let Some(p) = &app.gateway_prefix {
        let prefix = p.clone();
        r = r.route(
            p,
            get(move |req: Request| {
                let p = prefix.clone();
                async move {
                    let mut loc = format!("{p}/");
                    if let Some(q) = req.uri().query() {
                        loc.push('?');
                        loc.push_str(q);
                    }
                    (
                        StatusCode::TEMPORARY_REDIRECT,
                        [(LOCATION, HeaderValue::from_str(&loc).unwrap())],
                    )
                }
            }),
        );
    }

    r.layer(middleware::from_fn_with_state(app.clone(), auth::check))
        .layer(middleware::from_fn_with_state(app.clone(), headers))
        .with_state(app)
}

/// 在进入 Axum 路由匹配前剥离统一网关前缀（如 `/app/cloud.skyp.airhand/api/...` -> `/api/...`）；
/// 不带末尾斜杠的裸前缀保留给路由返回 `307 -> {prefix}/`，保证前端相对路径正确解析。
fn strip_prefix_in_place<B>(req: &mut Request<B>, prefix: Option<&str>) {
    let Some(p) = prefix else {
        return;
    };
    let path = req.uri().path();
    let Some(rest) = path.strip_prefix(p) else {
        return;
    };
    if !rest.starts_with('/') {
        return;
    }
    let new_pq = match req.uri().query() {
        Some(q) => format!("{rest}?{q}"),
        None => rest.to_string(),
    };
    if let Ok(pq) = new_pq.parse() {
        let mut parts = req.uri().clone().into_parts();
        parts.path_and_query = Some(pq);
        if let Ok(uri) = axum::http::Uri::from_parts(parts) {
            *req.uri_mut() = uri;
        }
    }
}

async fn headers(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    // Vite 输出的 assets/ 文件名里带内容哈希，可以一直缓存；其它（index.html、/api/*）每次都检查
    let path = req.uri().path();
    let immutable = path.contains("/assets/");
    let is_api = path.contains("/api/");
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(if app.allow_sameorigin_frame {
            CSP_SAMEORIGIN_FRAME
        } else {
            CSP_STRICT
        }),
    );
    h.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(
        X_FRAME_OPTIONS,
        HeaderValue::from_static(if app.allow_sameorigin_frame {
            "SAMEORIGIN"
        } else {
            "DENY"
        }),
    );
    h.insert(
        CACHE_CONTROL,
        HeaderValue::from_static(if immutable {
            "public, max-age=31536000, immutable"
        } else if is_api {
            "no-store"
        } else {
            "no-cache"
        }),
    );
    res
}

fn json_response<T: Serialize>(status: StatusCode, val: &T) -> Response {
    match serde_json::to_vec(val) {
        Ok(bytes) => (
            status,
            [(
                CONTENT_TYPE,
                HeaderValue::from_static("application/json; charset=utf-8"),
            )],
            bytes,
        )
            .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

fn json_error(status: StatusCode, detail: impl Into<String>) -> Response {
    json_response(
        status,
        &json!({
            "kind": "failed",
            "detail": detail.into(),
        }),
    )
}

fn check_write_access(headers: &HeaderMap, conn: Option<Extension<Conn>>) -> Result<(), Response> {
    let unix_socket = conn.is_some_and(|Extension(c)| c.unix_socket);
    if !console::same_origin(headers, unix_socket) {
        return Err(json_error(
            StatusCode::FORBIDDEN,
            "Cross-origin request rejected",
        ));
    }
    // 飞牛统一网关请求若带有 X-Trim-Isadmin=false，拒绝非管理员修改服务配置
    if let Some(is_admin) = headers.get("x-trim-isadmin").and_then(|v| v.to_str().ok())
        && !is_admin.trim().eq_ignore_ascii_case("true")
    {
        return Err(json_error(
            StatusCode::FORBIDDEN,
            "Administrator privileges required",
        ));
    }
    Ok(())
}

async fn read_json<T: for<'de> Deserialize<'de>>(req: Request) -> Result<T, Response> {
    let bytes: Bytes = to_bytes(req.into_body(), MAX_JSON_BODY)
        .await
        .map_err(|e| json_error(StatusCode::BAD_REQUEST, format!("invalid request body: {e}")))?;
    serde_json::from_slice(&bytes)
        .map_err(|e| json_error(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")))
}

async fn get_web_info(State(app): State<Arc<App>>) -> Response {
    json_response(
        StatusCode::OK,
        &json!({
            "httpsPort": app.https_port,
            "localRelayAvailable": app.relay.is_available(),
            "canPersistDevices": app.settings.can_persist_devices(),
        }),
    )
}

async fn get_server_config(State(app): State<Arc<App>>) -> Response {
    json_response(StatusCode::OK, &app.settings.server_config())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetServerReq {
    server: String,
    #[serde(default)]
    fingerprint: String,
}

async fn post_server_config(
    State(app): State<Arc<App>>,
    conn: Option<Extension<Conn>>,
    headers: HeaderMap,
    req: Request,
) -> Response {
    if let Err(resp) = check_write_access(&headers, conn) {
        return resp;
    }
    let body: SetServerReq = match read_json(req).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    match app
        .settings
        .set_server_config(&body.server, &body.fingerprint)
    {
        Ok(cfg) => json_response(StatusCode::OK, &cfg),
        Err(e) => json_error(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetRelaysReq {
    relays: Vec<RelayDto>,
}

async fn post_server_relays(
    State(app): State<Arc<App>>,
    conn: Option<Extension<Conn>>,
    headers: HeaderMap,
    req: Request,
) -> Response {
    if let Err(resp) = check_write_access(&headers, conn) {
        return resp;
    }
    let body: SetRelaysReq = match read_json(req).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    match app.settings.set_relays(body.relays) {
        Ok(cfg) => json_response(StatusCode::OK, &cfg),
        Err(e) => json_error(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

async fn get_devices(State(app): State<Arc<App>>) -> Response {
    json_response(StatusCode::OK, &app.settings.load_devices())
}

async fn post_devices(
    State(app): State<Arc<App>>,
    conn: Option<Extension<Conn>>,
    headers: HeaderMap,
    req: Request,
) -> Response {
    let unix_socket = conn.is_some_and(|Extension(c)| c.unix_socket);
    if !console::same_origin(&headers, unix_socket) {
        return json_error(StatusCode::FORBIDDEN, "Cross-origin request rejected");
    }
    let devices: Vec<serde_json::Value> = match read_json(req).await {
        Ok(d) => d,
        Err(resp) => return resp,
    };
    match app.settings.save_devices(devices) {
        Ok(()) => json_response(StatusCode::OK, &json!({ "ok": true })),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

async fn get_local_relay(State(app): State<Arc<App>>) -> Response {
    json_response(StatusCode::OK, &app.relay.status())
}

async fn post_local_relay(
    State(app): State<Arc<App>>,
    conn: Option<Extension<Conn>>,
    headers: HeaderMap,
    req: Request,
) -> Response {
    if let Err(resp) = check_write_access(&headers, conn) {
        return resp;
    }
    let body: UpdateLocalRelayReq = match read_json(req).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let app_cl = app.clone();
    let res = tokio::task::spawn_blocking(move || app_cl.relay.apply(body, &app_cl.settings)).await;
    match res {
        Ok(Ok(relay_status)) => json_response(
            StatusCode::OK,
            &json!({
                "relay": relay_status,
                "serverConfig": app.settings.server_config(),
            }),
        ),
        Ok(Err(e)) => json_error(StatusCode::BAD_REQUEST, format!("{e:#}")),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub async fn serve(
    listener: TcpListener,
    router: Router,
    tls: TlsAcceptor,
    gateway_prefix: Option<Arc<str>>,
    shutdown: impl Future<Output = ()>,
) {
    tokio::pin!(shutdown);
    loop {
        let (tcp, peer) = tokio::select! {
            r = listener.accept() => match r {
                Ok(c) => c,
                Err(e) => {
                    // 例如文件描述符用完了：稍等再试，不要空转
                    warn!("accepting a connection failed: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
            _ = &mut shutdown => return,
        };
        tokio::spawn(connection(
            tcp,
            peer,
            router.clone(),
            tls.clone(),
            gateway_prefix.clone(),
        ));
    }
}

#[cfg(unix)]
pub async fn serve_unix(
    listener: tokio::net::UnixListener,
    router: Router,
    gateway_prefix: Option<Arc<str>>,
    shutdown: impl Future<Output = ()>,
) {
    tokio::pin!(shutdown);
    let local_peer = SocketAddr::from(([127, 0, 0, 1], 0));
    loop {
        let stream = tokio::select! {
            r = listener.accept() => match r {
                Ok((s, _)) => s,
                Err(e) => {
                    warn!("accepting a unix socket connection failed: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
            _ = &mut shutdown => return,
        };
        let router = router.clone();
        let prefix = gateway_prefix.clone();
        tokio::spawn(async move {
            http1(
                stream,
                local_peer,
                Conn {
                    tls: false,
                    unix_socket: true,
                },
                prefix,
                router,
            )
            .await;
        });
    }
}

async fn connection(
    tcp: TcpStream,
    peer: SocketAddr,
    router: Router,
    tls: TlsAcceptor,
    gateway_prefix: Option<Arc<str>>,
) {
    // 输入事件、画面确认都是小消息，不能被 Nagle 算法攒着
    let _ = tcp.set_nodelay(true);
    let mut first = [0u8; 1];
    match tokio::time::timeout(HANDSHAKE_TIMEOUT, tcp.peek(&mut first)).await {
        Ok(Ok(1..)) => {}
        _ => return,
    }
    if first[0] == 0x16 {
        match tokio::time::timeout(HANDSHAKE_TIMEOUT, tls.accept(tcp)).await {
            Ok(Ok(stream)) => {
                http1(
                    stream,
                    peer,
                    Conn {
                        tls: true,
                        unix_socket: false,
                    },
                    gateway_prefix,
                    router,
                )
                .await
            }
            // 多半是浏览器还不信任自签名证书，用户确认之后会重新连接
            Ok(Err(e)) => debug!(%peer, "TLS handshake failed: {e}"),
            Err(_) => debug!(%peer, "TLS handshake timed out"),
        }
    } else {
        http1(
            tcp,
            peer,
            Conn {
                tls: false,
                unix_socket: false,
            },
            gateway_prefix,
            router,
        )
        .await;
    }
}

async fn http1<I>(
    io: I,
    peer: SocketAddr,
    conn_info: Conn,
    gateway_prefix: Option<Arc<str>>,
    router: Router,
) where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let service = router.map_request(move |mut req: Request<Incoming>| {
        strip_prefix_in_place(&mut req, gateway_prefix.as_deref());
        req.extensions_mut().insert(ConnectInfo(peer));
        req.extensions_mut().insert(conn_info);
        req
    });
    let conn = hyper::server::conn::http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(30))
        .serve_connection(TokioIo::new(io), TowerToHyperService::new(service))
        .with_upgrades();
    if let Err(e) = conn.await {
        debug!(%peer, "HTTP connection ended: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csp_allows_wasm_and_blob_media() {
        for csp in [CSP_STRICT, CSP_SAMEORIGIN_FRAME] {
            assert!(csp.contains("script-src 'self' 'wasm-unsafe-eval';"));
            assert!(csp.contains("media-src 'self' blob:;"));
        }
    }
}
