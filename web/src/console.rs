//! 浏览器控制台的 WebSocket（`/ws`）。每个连接就是一个控制台（或每台附加中转服务器一条连接，`?relay=<server>`），
//! 有自己的控制端服务和到中转服务器的连接，标签页关掉时它的会话全部断开。
//!
//! 协议和桌面版一样，见 `airhand_link::console`；这里只管接受连接（检查 Origin 与 `?relay=`）、把 axum 的 WebSocket 接上去。
//! 当用户在网页「设置 → 服务器」中修改服务器或开启本机中继时，`settings.watch_link()` / `watch_relays()` 发出通知，
//! 当前连接断开并立即由前端用新配置自动重连。

use std::net::SocketAddr;
use std::sync::Arc;

use airhand_link::console::{self, MAX_MESSAGE, Setup, WsMessage};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Extension, State};
use axum::http::header::{HOST, ORIGIN};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt, future};
use serde_json::json;
use tracing::{info, warn};

use crate::http::{App, Conn};

fn decode_query_component(raw: &str) -> Result<String, ()> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err(());
                }
                let hi = (bytes[i + 1] as char).to_digit(16).ok_or(())?;
                let lo = (bytes[i + 2] as char).to_digit(16).ok_or(())?;
                out.push(((hi << 4) | lo) as u8);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| ())
}

/// 不带参数是主服务器。指定了附加服务器时，任何解析错误都不能回退到主服务器。
fn target(uri: &Uri) -> Result<Option<String>, ()> {
    let Some(query) = uri.query() else {
        return Ok(None);
    };
    if query.contains('&') {
        return Err(());
    }
    let (k, v) = query.split_once('=').ok_or(())?;
    let key = decode_query_component(k)?;
    let val = decode_query_component(v)?;
    if key == "relay" && !val.is_empty() {
        Ok(Some(val))
    } else {
        Err(())
    }
}

pub async fn upgrade(
    ws: WebSocketUpgrade,
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    conn: Option<Extension<Conn>>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let unix_socket = conn.is_some_and(|Extension(c)| c.unix_socket);
    if !same_origin(&headers, unix_socket) {
        warn!(%peer, origin = ?headers.get(ORIGIN), "rejected a WebSocket opened by another website");
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(relay) = target(&uri) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if let Some(ref srv) = relay
        && app.settings.relay_link(srv).is_none()
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    ws.max_message_size(MAX_MESSAGE)
        .on_upgrade(move |socket| run(socket, app, peer, relay))
}

/// 防止别的网站在用户的浏览器里偷偷连上来（浏览器总会带上 Origin）。
/// 经过反向代理时，代理需要保留 Host，或者设置 X-Forwarded-Host；
/// 通过飞牛统一网关本机 Unix Socket 转发且携带 `X-Trim-Userid` 会话头时（部分网关会把 Host 设为 localhost），同样放行非 null 的 Origin。
pub fn same_origin(headers: &HeaderMap, unix_socket: bool) -> bool {
    let Some(origin) = headers.get(ORIGIN) else {
        // 不是浏览器
        return true;
    };
    let Some(origin) = origin
        .to_str()
        .ok()
        .and_then(|o| o.split_once("://"))
        .map(|(_, host)| host)
        .filter(|h| !h.is_empty())
    else {
        return false;
    };
    let host_matches = [HOST.as_str(), "x-forwarded-host"]
        .into_iter()
        .filter_map(|h| headers.get(h)?.to_str().ok())
        .filter_map(|v| v.split(',').next())
        .any(|h| h.trim().eq_ignore_ascii_case(origin));
    if host_matches {
        return true;
    }
    unix_socket && headers.contains_key("x-trim-userid")
}

async fn run(socket: WebSocket, app: Arc<App>, peer: SocketAddr, relay: Option<String>) {
    info!(%peer, relay = relay.as_deref().unwrap_or("primary"), "console opened");
    let socket = socket
        .with(|m| future::ready(Ok::<_, axum::Error>(to_axum(m))))
        .map(|m| m.map(from_axum));
    let mut links = app.settings.watch_link();
    let mut relays = app.settings.watch_relays();
    let (link, choice_srv, choice_fp) = if let Some(ref srv) = relay {
        let _ = relays.borrow_and_update();
        let Some(found) = app.settings.relay_link(srv) else {
            return;
        };
        found
    } else {
        let link = links.borrow_and_update().clone();
        let srv = link.server.clone();
        (link, srv, String::new())
    };
    let setup = Setup {
        link: link.clone(),
        identity: app.identity.clone(),
        // 界面语言由浏览器自己决定
        info: json!({
            "version": env!("CARGO_PKG_VERSION"),
            "server": link.server,
            "pinned": link.pinned(),
            // 被控端看到的控制端名称
            "hostname": link.name,
        }),
        report: None,
        clipboard: None,
        session: None,
        video: None,
    };
    tokio::select! {
        r = console::serve(socket, setup) => match r {
            Ok(()) => info!(%peer, "console closed"),
            Err(e) => info!(%peer, "console closed: {e:#}"),
        },
        Ok(()) = links.changed(), if relay.is_none() => {
            info!(%peer, "primary relay server settings changed, reconnecting console");
        },
        Ok(_) = relays.wait_for(|list| !list.iter().any(|r| r.server == choice_srv && r.fingerprint == choice_fp)),
            if relay.is_some() =>
        {
            info!(%peer, relay = %choice_srv, "selected relay changed, reconnecting console");
        }
    }
}

fn from_axum(m: Message) -> WsMessage {
    match m {
        Message::Text(t) => WsMessage::Text(t.as_str().to_owned()),
        Message::Binary(b) => WsMessage::Binary(b),
        Message::Ping(_) | Message::Pong(_) => WsMessage::Ping,
        Message::Close(_) => WsMessage::Close,
    }
}

fn to_axum(m: WsMessage) -> Message {
    match m {
        WsMessage::Text(t) => Message::Text(t.into()),
        WsMessage::Binary(b) => Message::Binary(b),
        WsMessage::Ping => Message::Ping(Default::default()),
        WsMessage::Close => Message::Close(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn origin_check() {
        let h = |pairs: &[(&str, &str)]| {
            let mut m = HeaderMap::new();
            for (k, v) in pairs {
                m.insert(
                    axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                    HeaderValue::from_str(v).unwrap(),
                );
            }
            m
        };
        assert!(same_origin(&h(&[("host", "nas:8080")]), false));
        assert!(same_origin(
            &h(&[("host", "nas:8080"), ("origin", "https://nas:8080")]),
            false
        ));
        assert!(same_origin(
            &h(&[("host", "NAS:8080"), ("origin", "http://nas:8080")]),
            false
        ));
        assert!(!same_origin(
            &h(&[
                ("host", "localhost:8080"),
                ("origin", "https://evil.example")
            ]),
            false
        ));
        assert!(!same_origin(
            &h(&[
                ("host", "localhost:8080"),
                ("origin", "http://localhost:8081")
            ]),
            false
        ));
        assert!(!same_origin(
            &h(&[("host", "nas:8080"), ("origin", "null")]),
            false
        ));
        // 反向代理改了 Host，但带了 X-Forwarded-Host
        assert!(same_origin(
            &h(&[
                ("host", "127.0.0.1:8080"),
                ("x-forwarded-host", "airhand.example.com"),
                ("origin", "https://airhand.example.com")
            ]),
            false
        ));
        // 飞牛统一网关本机 Unix Socket 转发且携带 X-Trim-Userid
        assert!(same_origin(
            &h(&[
                ("host", "localhost"),
                ("x-trim-userid", "1000"),
                ("origin", "https://192.168.89.111:5667")
            ]),
            true
        ));
        assert!(!same_origin(
            &h(&[
                ("host", "localhost"),
                ("x-trim-userid", "1000"),
                ("origin", "null")
            ]),
            true
        ));
    }

    #[test]
    fn relay_query_parsing() {
        let parse = |u: &str| target(&u.parse::<Uri>().unwrap());
        assert_eq!(parse("/ws"), Ok(None));
        assert_eq!(
            parse("/ws?relay=extra.example.com%3A4433"),
            Ok(Some("extra.example.com:4433".into()))
        );
        assert_eq!(
            parse("/ws?relay=%5B2001%3Adb8%3A%3A1%5D%3A4433"),
            Ok(Some("[2001:db8::1]:4433".into()))
        );
        assert_eq!(parse("/ws?relay="), Err(()));
        assert_eq!(parse("/ws?other=1"), Err(()));
        assert_eq!(parse("/ws?relay=a:4433&relay=b:4433"), Err(()));
        assert_eq!(parse("/ws?relay=%ZZ"), Err(()));
    }

    #[test]
    fn message_conversion() {
        for m in [
            WsMessage::Text("{}".into()),
            WsMessage::Binary(vec![1, 2].into()),
            WsMessage::Ping,
            WsMessage::Close,
        ] {
            assert_eq!(from_axum(to_axum(m.clone())), m);
        }
        assert_eq!(
            from_axum(Message::Pong(Default::default())),
            WsMessage::Ping
        );
    }
}
