//! 浏览器和控制端服务之间的 WebSocket 协议。
//!
//! [`crate::console`] 接受连接后交给 [`serve`]。每条连接就是一个控制台，
//! 有自己的控制端服务（[`ControllerService`]）和可选的中转连接，WebSocket 断了它的会话全部断开。
//! 媒体包原样交给浏览器的 Worker（`web/ui/src/lib/console-worker.ts`），剪贴板由浏览器自己同步。
//!
//! # 协议
//!
//! 控制台 → 服务：
//! * 文本（JSON，camelCase）：`{"id": 1, "cmd": "connect", ...参数}`，命令见 [`Call`]：`appInfo`、`connect`、`connectLan`、`ping`，
//!   加上对会话的操作 [`Command`]（和 Android 一样）。带 `id` 的会收到回复；不带的（输入事件这类高频消息）不回复。
//!   一条连接上的命令按收到的先后执行（例如按下和松开）；
//! * 二进制，不走 JSON、不回复：
//!   * 画面确认（每帧都有）：`1u8 | sid u32 LE | seq u32 LE | 第几路 u8`（[`parse_ack`]；第 0 路可以不写最后一个字节）；
//!   * 麦克风的声音包（每 20 ms 一个，见 [`airhand_link::controller`] 的"麦克风"）：`2u8 | sid u32 LE | 声音包`（[`parse_mic`]，
//!     声音包是 `airhand_proto::media` 的格式：头 + Opus 包）；
//!   * 剪贴板里的文件的内容（控制台这边复制的、被控端来取，见下面的"剪贴板里的文件"）：
//!     `3u8 | req u32 LE | 错误 u32 LE | 数据`（[`parse_file`]）；
//!   * 摄像头的画面：`4u8 | sid u32 LE | generation u32 LE | JPEG`（[`parse_camera`]）。
//!
//! 服务 → 控制台：
//! * 文本（JSON），见 [`Out`]：
//!   * `{"type": "reply", "id": 1, "ok": 结果}` 或 `{"type": "reply", "id": 1, "err": Problem}`
//!   * `{"type": "server", "server": 地址, "state": ServerState}`：本连接的中转目标和状态，连上时和有变化时发
//!     第一条还会带上 `lanTargets`（启用时）：控制端服务允许的局域网目标，不是浏览器自己的网络。
//!   * `{"type": "event", "ch": 3, "event": SessionEvent}`：会话事件
//!   * `{"type": "hostOnline", "code": 123456}`：在等的被控端上线了（见 [`HostOnline`]）
//!   * `{"type":"devicePresence","generation":1,"online":[123456],"offline":[]}`：`watchDevices` 的完整快照
//! * 二进制：`ch u32 LE | 媒体包`（`airhand_proto::media`）。`ch` 是 [`FILE_CHANNEL`] 的是剪贴板里的文件的内容：
//!   `FILE_CHANNEL | req u32 LE | 错误 u32 LE | 数据`（见下面的"剪贴板里的文件"）
//!
//! `ch` 是控制台在 `connect` 时自己选的编号：会话的第一批数据可能比 `connect` 的回复先到，控制台靠它认出是哪个会话的。
//! 控制台收到画面后发确认（累积确认，连着到的几帧只确认最后一帧）。
//!
//! # 剪贴板里的文件
//!
//! 见 [`airhand_link::files`]。控制台的文件在浏览器里，内容也经这条 WebSocket：
//!
//! * 控制台复制了文件（粘贴时、拖到画面上）：`offerFiles` 带会话 `sid`、控制台为这次复制选的唯一编号 `offer` 和清单。
//!   被控端来取时服务问控制台：`{"type": "fileList", "sid", "offer", "req", "path"}` 答 `fileListed`；
//!   `{"type": "fileRead", "sid", "offer", "req", "path", "offset", "len"}`
//!   答二进制的 `3u8 | req | 错误 | 数据`（比 `len` 短就是到末尾了）。错误是 `FileError` 的编号，没有错误是 `u32::MAX`；
//! * 被控端复制了文件（`SessionEvent::ClipboardFiles`），控制台要下载：`remoteList` 答 `{"entries", "error"}`；
//!   `remoteRead`（不带 id，带 `req`）答二进制的 `FILE_CHANNEL | req | 错误 | 数据`；读完了 `remoteClose`。

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use airhand_link::controller::{
    ClipboardMode, Command, ConnectOptions, ControllerService, HostOnline, SessionEvent, SessionUi,
    UiClosed, policy,
};
use airhand_link::files::{Provider, RemoteFile};
use airhand_link::net::Report;
use airhand_link::secure::Identity;
use airhand_link::{LinkConfig, Problem, ServerState};
use airhand_proto::files::{FileEntry, FileError};
use airhand_proto::signal::{DevicePresence, WatchedDevice};
use anyhow::{Result, anyhow};
use axum::body::Bytes;
use axum::extract::ws::Message;
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::task::JoinSet;
use tracing::debug;

use crate::lan::LanAllow;

/// 控制台发来的单条消息上限（剪贴板文本最多 1 MiB，JSON 转义后可能变大）
pub(super) const MAX_MESSAGE: usize = 4 << 20;
/// 发往控制台的消息最多排这么多条、这么多字节。被控端的在途帧控制让画面不会积压，
/// 排满了说明控制台那边已经停止接收（例如电脑睡眠了），直接断开
const OUTBOX: usize = 1024;
const OUTBOX_BYTES: usize = 32 << 20;
/// WebSocket 心跳：浏览器会自动回应（后台标签页也一样）
const PING_EVERY: Duration = Duration::from_secs(15);
/// 这么久没收到控制台的任何消息（包括心跳回应）就断开
const IDLE_TIMEOUT: Duration = Duration::from_secs(45);
/// 同时进行中的 `connect`
const MAX_CONNECTING: usize = 64;
/// 每个控制台同时进行的 `remoteList` 和 `remoteRead`，每次读取最多分配 `FILE_CHUNK` 字节的读缓冲
const MAX_FILE_REQUESTS: usize = 16;

/// 二进制消息的类型：画面确认
const BINARY_ACK: u8 = 1;
/// 二进制消息的类型：麦克风的声音包
const BINARY_MIC: u8 = 2;
/// 二进制消息的类型：控制台这边复制的文件的内容（见模块说明的"剪贴板里的文件"）
const BINARY_FILE: u8 = 3;
/// `4 | sid u32 LE | generation u32 LE | baseline JPEG`
const BINARY_CAMERA: u8 = 4;
/// 服务 → 控制台的二进制消息里，这个通道号是剪贴板里的文件的内容（控制台不会把它选做会话的通道）
const FILE_CHANNEL: u32 = u32::MAX;
/// 文件的内容里"没有错误"
const NO_ERROR: u32 = u32::MAX;
/// 控制台一次最多读这么多（两个方向一样）
const FILE_CHUNK: u32 = 1 << 20;
/// 等控制台回答（列目录、一块数据）最多这么久
const FILE_WAIT: Duration = Duration::from_secs(60);

/// 控制台发来的二进制画面确认 `1u8 | sid u32 LE | seq u32 LE | 第几路 u8` → `(sid, 第几路, seq)`。
/// 第 0 路可以不写最后一个字节
fn parse_ack(b: &[u8]) -> Option<(u32, u8, u32)> {
    let (head, stream) = match b.len() {
        10 => (&b[..9], b[9]),
        _ => (b, 0),
    };
    let [BINARY_ACK, s0, s1, s2, s3, q0, q1, q2, q3] = *head else {
        return None;
    };
    Some((
        u32::from_le_bytes([s0, s1, s2, s3]),
        stream,
        u32::from_le_bytes([q0, q1, q2, q3]),
    ))
}

/// 控制台发来的麦克风声音包 `2u8 | sid u32 LE | 声音包` → `(sid, 声音包)`（声音包对不对由会话检查）
fn parse_mic(b: &Bytes) -> Option<(u32, Bytes)> {
    let [BINARY_MIC, s0, s1, s2, s3, ..] = **b else {
        return None;
    };
    Some((u32::from_le_bytes([s0, s1, s2, s3]), b.slice(5..)))
}

fn parse_camera(b: &Bytes) -> Option<(u32, u32, Bytes)> {
    if b.first() != Some(&BINARY_CAMERA)
        || !(10..=9 + airhand_proto::session::MAX_CAMERA_JPEG).contains(&b.len())
    {
        return None;
    }
    let sid = u32::from_le_bytes(b[1..5].try_into().ok()?);
    let generation = u32::from_le_bytes(b[5..9].try_into().ok()?);
    Some((sid, generation, b.slice(9..)))
}

/// 控制台发来的文件内容 `3u8 | req u32 LE | 错误 u32 LE | 数据` → `(req, 结果)`
fn parse_file(b: &Bytes) -> Option<(u32, Result<Bytes, FileError>)> {
    let [BINARY_FILE, r0, r1, r2, r3, e0, e1, e2, e3, ..] = **b else {
        return None;
    };
    let req = u32::from_le_bytes([r0, r1, r2, r3]);
    Some((
        req,
        match u32::from_le_bytes([e0, e1, e2, e3]) {
            NO_ERROR => Ok(b.slice(9..)),
            code => Err(FileError::from_code(code)),
        },
    ))
}

/// 发给控制台的文件内容 `FILE_CHANNEL | req | 错误 | 数据`
fn file_message(req: u32, r: Result<&[u8], FileError>) -> Bytes {
    let (err, data) = match r {
        Ok(d) => (NO_ERROR, d),
        Err(e) => (e.code(), &[][..]),
    };
    let mut b = Vec::with_capacity(12 + data.len());
    b.extend_from_slice(&FILE_CHANNEL.to_le_bytes());
    b.extend_from_slice(&req.to_le_bytes());
    b.extend_from_slice(&err.to_le_bytes());
    b.extend_from_slice(data);
    Bytes::from(b)
}

/// 控制台 → 服务的命令
#[derive(Debug, Deserialize)]
#[serde(
    tag = "cmd",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Call {
    AppInfo,
    WatchDevices {
        generation: u32,
        devices: Vec<WatchedDevice>,
    },
    /// 连接被控端：`code`、`ch`，加上 [`ConnectOptions`] 的字段
    /// （重连凭证、记下的对方公钥、配对码、开始时的画质和声音，和 Android 一样）
    Connect {
        code: String,
        ch: u32,
        #[serde(flatten)]
        opts: ConnectOptions,
    },
    ConnectLan {
        address: String,
        ch: u32,
        #[serde(flatten)]
        opts: ConnectOptions,
    },
    /// 测量控制台到这里的往返时间
    Ping,
    /// 控制台这边复制了文件（用户选中的那几项）：公告给被控端（见模块说明的"剪贴板里的文件"）
    OfferFiles {
        sid: u32,
        offer: u32,
        items: Vec<FileEntry>,
    },
    /// 回答服务的 `fileList`
    FileListed {
        req: u32,
        #[serde(default)]
        entries: Vec<FileEntry>,
        #[serde(default)]
        error: Option<FileError>,
    },
    /// 被控端复制的文件（公告 `clip`）：列出目录
    RemoteList {
        sid: u32,
        clip: u32,
        path: Vec<String>,
        #[serde(default)]
        recursive: bool,
    },
    /// 被控端复制的文件：从 `offset` 开始读最多 `len` 字节（`file` 是控制台选的编号，一个文件一个：服务开着它接着读），
    /// 二进制地回答（`req`）
    RemoteRead {
        sid: u32,
        clip: u32,
        file: u32,
        req: u32,
        path: Vec<String>,
        size: u64,
        #[serde(default)]
        mtime: Option<u64>,
        offset: u64,
        len: u32,
    },
    /// 不再读这个文件了
    RemoteClose {
        sid: u32,
        file: u32,
    },
    /// 对会话的操作（输入、画质……）
    #[serde(untagged)]
    Session(Command),
}

#[derive(Debug, Deserialize)]
struct Request {
    #[serde(default)]
    id: Option<u32>,
    #[serde(flatten)]
    call: Call,
}

/// 服务 → 控制台的文本消息
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum Out<'a> {
    #[serde(rename = "reply")]
    ConnectionFailed {
        id: u32,
        err: policy::Failure,
    },
    Reply {
        id: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        ok: Option<Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        err: Option<Problem>,
    },
    Server {
        server: &'a str,
        state: &'a ServerState,
        #[serde(rename = "lanTargets", skip_serializing_if = "Option::is_none")]
        lan_targets: Option<&'a [SocketAddr]>,
    },
    Event {
        ch: u32,
        event: &'a SessionEvent,
    },
    HostOnline {
        code: u32,
    },
    DevicePresence(&'a DevicePresence),
    /// 被控端要控制台这边复制的文件：列出目录（答 `fileListed`）
    FileList {
        sid: u32,
        offer: u32,
        req: u32,
        path: Vec<String>,
    },
    /// 读一块（答二进制的 `3u8 | req | 错误 | 数据`）
    FileRead {
        sid: u32,
        offer: u32,
        req: u32,
        path: Vec<String>,
        offset: u64,
        len: u32,
    },
}

/// 和一个控制台的会话：直到 WebSocket 断开（或者控制台停止响应、不再接收）才返回。
/// 返回时控制端服务随之停止，会话全部断开。正常关闭返回 `Ok`
pub(super) async fn serve<S, E>(
    socket: S,
    link: Arc<LinkConfig>,
    identity: Identity,
    lan: Arc<LanAllow>,
) -> Result<()>
where
    S: Stream<Item = Result<Message, E>> + Sink<Message, Error = E> + Send,
    E: std::fmt::Display,
{
    let (mut sink, mut stream) = socket.split();
    let (out, mut rx) = Outbox::channel(OUTBOX, OUTBOX_BYTES);
    let overflow = out.overflow.clone();

    let writer = async move {
        let mut ping = tokio::time::interval(PING_EVERY);
        ping.tick().await;
        loop {
            let (msg, _permit) = tokio::select! {
                m = rx.recv() => match m {
                    Some(m) => (m.message, Some(m.permit)),
                    None => return,
                },
                _ = ping.tick() => (Message::Ping(Bytes::new()), None),
            };
            if let Err(e) = sink.send(msg).await {
                debug!("sending to the console failed: {e}");
                return;
            }
        }
    };

    let _ = out.json(&Out::Server {
        server: &link.server,
        state: &ServerState::Connecting,
        lan_targets: (!lan.targets().is_empty()).then_some(lan.targets()),
    });
    let report: Report = {
        let server = link.server.clone();
        let out = out.clone();
        let last = Mutex::new(ServerState::Connecting);
        Arc::new(move |s: ServerState| {
            let mut last = last.lock().unwrap();
            if *last != s {
                let _ = out.json(&Out::Server {
                    server: &server,
                    state: &s,
                    lan_targets: None,
                });
                *last = s;
            }
        })
    };
    let host_online: HostOnline = {
        let out = out.clone();
        Arc::new(move |code| {
            let _ = out.json(&Out::HostOnline { code });
        })
    };
    let mut console = Console {
        lan,
        lan_only: link.is_lan(),
        info: serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "server": link.server,
            "pinned": link.pinned(),
            "hostname": link.name,
        }),
        svc: Arc::new(ControllerService::start(
            link,
            Handle::current(),
            report,
            host_online,
            identity,
        )),
        local: Arc::new(LocalLink {
            out: out.clone(),
            pending: Mutex::default(),
        }),
        remote: HashMap::new(),
        out,
        tasks: ConsoleTasks::default(),
    };

    let reader = async {
        while let Some(msg) = console.tasks.next_message(&mut stream).await? {
            let msg = match msg {
                Ok(m) => m,
                // 多半是标签页被关掉、网络断了（没有正常的关闭握手），和正常关闭一样处理
                Err(e) => {
                    debug!("receiving from the console failed: {e}");
                    break;
                }
            };
            match msg {
                Message::Text(text) => console.handle(&text),
                Message::Binary(b) => {
                    if let Some((sid, stream, seq)) = parse_ack(&b) {
                        let _ = console.svc.ack(sid, stream, seq);
                    } else if let Some((sid, packet)) = parse_mic(&b) {
                        let _ = console.svc.mic(sid, packet);
                    } else if let Some((sid, generation, jpeg)) = parse_camera(&b) {
                        console.svc.camera(sid, generation, jpeg);
                    } else if let Some((req, data)) = parse_file(&b) {
                        console.local.reply(req, Reply::Data(data));
                    }
                }
                Message::Close(_) => break,
                Message::Ping(_) | Message::Pong(_) => {}
            }
        }
        Ok(())
    };

    tokio::select! {
        r = reader => r,
        () = writer => Ok(()),
        _ = overflow.notified() => Err(anyhow!("the console isn't receiving anymore")),
    }
    // console 在这里释放：中止连接和文件请求，断开所有会话和到中转服务器的连接
}

struct Queued {
    message: Message,
    /// 直到 WebSocket 写完才释放这条消息占用的字节数。
    permit: OwnedSemaphorePermit,
}

#[derive(Clone)]
struct Outbox {
    tx: mpsc::Sender<Queued>,
    overflow: Arc<Notify>,
    /// 排着的字节数
    budget: Arc<Semaphore>,
}

impl Outbox {
    fn channel(messages: usize, bytes: usize) -> (Self, mpsc::Receiver<Queued>) {
        let (tx, rx) = mpsc::channel(messages);
        let out = Self {
            tx,
            overflow: Arc::new(Notify::new()),
            budget: Arc::new(Semaphore::new(bytes)),
        };
        (out, rx)
    }

    fn push(&self, message: Message) -> Result<(), UiClosed> {
        let len = match &message {
            Message::Text(t) => t.len(),
            Message::Binary(b) | Message::Ping(b) | Message::Pong(b) => b.len(),
            Message::Close(_) => 0,
        };
        let permit = self
            .budget
            .clone()
            .try_acquire_many_owned(len.clamp(1, u32::MAX as usize) as u32)
            .map_err(|_| {
                self.overflow.notify_one();
                UiClosed
            })?;
        match self.tx.try_send(Queued { message, permit }) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                self.overflow.notify_one();
                Err(UiClosed)
            }
            Err(TrySendError::Closed(_)) => Err(UiClosed),
        }
    }

    fn json(&self, v: &impl Serialize) -> Result<(), UiClosed> {
        let text = serde_json::to_string(v).map_err(|_| UiClosed)?;
        self.push(Message::Text(text.into()))
    }

    fn reply(&self, id: Option<u32>, result: Result<Value, Problem>) {
        let Some(id) = id else { return };
        let (ok, err) = match result {
            Ok(v) => (Some(v), None),
            Err(e) => (None, Some(e)),
        };
        let _ = self.json(&Out::Reply { id, ok, err });
    }

    fn listed(&self, id: Option<u32>, result: Result<Vec<FileEntry>, FileError>) {
        let (entries, error) = match result {
            Ok(entries) => (entries, None),
            Err(e) => (Vec::new(), Some(e)),
        };
        self.reply(
            id,
            Ok(serde_json::json!({ "entries": entries, "error": error })),
        );
    }

    fn file(&self, req: u32, result: Result<&[u8], FileError>) {
        let _ = self.push(Message::Binary(file_message(req, result)));
    }
}

/// 一个会话的输出：带上控制台选的 `ch` 发给控制台
struct ConsoleUi {
    ch: u32,
    out: Outbox,
}

impl SessionUi for ConsoleUi {
    fn packet(&self, mut packet: Vec<u8>) -> Result<(), UiClosed> {
        // 解密后原缓冲还留着标签和计数（24 字节）的容量，直接用它放通道号，避免再分配整包
        let len = packet.len();
        packet.resize(len + 4, 0);
        packet.copy_within(..len, 4);
        packet[..4].copy_from_slice(&self.ch.to_le_bytes());
        self.out.push(Message::Binary(packet.into()))
    }

    fn event(&self, event: SessionEvent) -> Result<(), UiClosed> {
        self.out.json(&Out::Event {
            ch: self.ch,
            event: &event,
        })
    }
}

struct Console {
    svc: Arc<ControllerService>,
    lan: Arc<LanAllow>,
    lan_only: bool,
    /// 控制台这边复制的文件：被控端来取时问控制台
    local: Arc<LocalLink>,
    /// 控制台在读的被控端复制的文件：(sid, 控制台选的编号) → 文件
    remote: HashMap<(u32, u32), Arc<tokio::sync::Mutex<RemoteFile>>>,
    out: Outbox,
    info: Value,
    tasks: ConsoleTasks,
}

impl Drop for Console {
    fn drop(&mut self) {
        // Provider 在阻塞线程里等浏览器回答，不能靠中止异步任务唤醒。
        self.local.close();
    }
}

/// 两类任务分别限额；控制台关闭时丢掉两个 JoinSet，中止还没完成的任务。
#[derive(Default)]
struct ConsoleTasks {
    connecting: JoinSet<()>,
    files: JoinSet<()>,
}

impl ConsoleTasks {
    /// 等消息时优先回收已完成的任务，不把任务完成当作浏览器的活动。
    async fn next_message<S: Stream + Unpin>(&mut self, stream: &mut S) -> Result<Option<S::Item>> {
        let next = tokio::time::timeout(IDLE_TIMEOUT, stream.next());
        tokio::pin!(next);
        loop {
            tokio::select! {
                biased;
                // 普通错误由任务自己回复。任务异常退出时结束连接，不能让浏览器一直等丢失的回复。
                Some(done) = self.connecting.join_next(), if !self.connecting.is_empty() => done?,
                Some(done) = self.files.join_next(), if !self.files.is_empty() => done?,
                msg = &mut next => return msg.map_err(|_| anyhow!("the console stopped responding")),
            }
        }
    }

    /// 在打开文件、分配缓冲或启动任务之前按各自的协议拒绝超额请求。关闭文件和回答请求不受限。
    fn reject_if_busy(&self, request: &Request, out: &Outbox) -> bool {
        match request.call {
            Call::Connect { .. } | Call::ConnectLan { .. }
                if self.connecting.len() >= MAX_CONNECTING =>
            {
                out.reply(
                    request.id,
                    Err(Problem::failed("too many pending connections")),
                );
            }
            Call::RemoteList { .. } if self.files.len() >= MAX_FILE_REQUESTS => {
                out.listed(request.id, Err(FileError::Busy));
            }
            Call::RemoteRead { req, .. } if self.files.len() >= MAX_FILE_REQUESTS => {
                out.file(req, Err(FileError::Busy));
            }
            _ => return false,
        }
        true
    }
}

/// 控制台对服务的请求的回答
enum Reply {
    Listed(Result<Vec<FileEntry>, FileError>),
    Data(Result<Bytes, FileError>),
}

/// 问控制台要它那边复制的文件（见模块说明的"剪贴板里的文件"）：发请求、阻塞地等回答
///（在 `spawn_blocking` 的线程上，见 [`Provider`]）
struct LocalLink {
    out: Outbox,
    pending: Mutex<PendingFiles>,
}

#[derive(Default)]
struct PendingFiles {
    next: u32,
    closed: bool,
    replies: HashMap<u32, std::sync::mpsc::Sender<Reply>>,
}

impl LocalLink {
    fn call(&self, msg: impl FnOnce(u32) -> Out<'static>) -> Option<Reply> {
        let (tx, rx) = std::sync::mpsc::channel();
        let req = {
            let mut pending = self.pending.lock().unwrap();
            if pending.closed {
                return None;
            }
            // 回复只带 req。同一条连接上不能复用编号，否则迟到的回复会交给别的公告。
            let req = pending.next.checked_add(1)?;
            pending.next = req;
            pending.replies.insert(req, tx);
            req
        };
        let sent = self.out.json(&msg(req)).is_ok();
        let got = sent.then(|| rx.recv_timeout(FILE_WAIT).ok()).flatten();
        self.pending.lock().unwrap().replies.remove(&req);
        got
    }

    fn reply(&self, req: u32, r: Reply) {
        if let Some(tx) = self.pending.lock().unwrap().replies.remove(&req) {
            let _ = tx.send(r);
        }
    }

    fn close(&self) {
        let mut pending = self.pending.lock().unwrap();
        pending.closed = true;
        pending.replies.clear();
    }
}

/// 浏览器这边复制的文件：被控端来取时问控制台
struct ConsoleFiles {
    link: Arc<LocalLink>,
    sid: u32,
    offer: u32,
    items: Vec<FileEntry>,
    /// 列过的（打开时要它的大小、修改时间）：完整路径 → 样子
    known: Mutex<HashMap<Vec<String>, FileEntry>>,
}

impl Provider for ConsoleFiles {
    fn items(&self) -> Vec<FileEntry> {
        self.items.clone()
    }

    fn read_dir(&self, path: &[String]) -> Result<Vec<FileEntry>, FileError> {
        let got = self.link.call(|req| Out::FileList {
            sid: self.sid,
            offer: self.offer,
            req,
            path: path.to_vec(),
        });
        let entries = match got {
            Some(Reply::Listed(r)) => r?,
            _ => return Err(FileError::Closed),
        };
        let mut known = self.known.lock().unwrap();
        for e in &entries {
            let mut full = path.to_vec();
            full.extend(e.path.iter().cloned());
            known.insert(full, e.clone());
        }
        Ok(entries)
    }

    fn open(
        &self,
        path: &[String],
        offset: u64,
    ) -> Result<(Box<dyn std::io::Read + Send>, FileEntry), FileError> {
        let entry = match path {
            [one] => self.items.iter().find(|i| i.name() == one).cloned(),
            _ => self.known.lock().unwrap().get(path).cloned(),
        }
        .ok_or(FileError::NotFound)?;
        let reader = ConsoleReader {
            link: self.link.clone(),
            sid: self.sid,
            offer: self.offer,
            path: path.to_vec(),
            pos: offset,
            size: entry.size,
        };
        Ok((
            Box::new(reader),
            FileEntry {
                path: vec![entry.name().to_string()],
                ..entry
            },
        ))
    }
}

/// 控制台这边的一个文件
struct ConsoleReader {
    link: Arc<LocalLink>,
    sid: u32,
    offer: u32,
    path: Vec<String>,
    pos: u64,
    size: u64,
}

impl std::io::Read for ConsoleReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() || self.pos >= self.size {
            return Ok(0);
        }
        let len = (buf.len() as u64)
            .min(FILE_CHUNK as u64)
            .min(self.size - self.pos) as u32;
        let got = self.link.call(|req| Out::FileRead {
            sid: self.sid,
            offer: self.offer,
            req,
            path: self.path.clone(),
            offset: self.pos,
            len,
        });
        match got {
            Some(Reply::Data(Ok(data))) => {
                let n = data.len().min(buf.len());
                buf[..n].copy_from_slice(&data[..n]);
                self.pos += n as u64;
                Ok(n)
            }
            Some(Reply::Data(Err(FileError::Denied))) => {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
            _ => Err(std::io::Error::other("the console didn't give the file")),
        }
    }
}

/// Only a parsed, allowlisted endpoint can enter the LAN branch.
enum Destination {
    Relay(String),
    Lan(SocketAddr),
}

impl Console {
    fn connect(&mut self, id: Option<u32>, target: Destination, ch: u32, opts: ConnectOptions) {
        let (svc, out) = (self.svc.clone(), self.out.clone());
        self.tasks.connecting.spawn(async move {
            let ui = Arc::new(ConsoleUi {
                ch,
                out: out.clone(),
            });
            let result = match target {
                Destination::Relay(code) => {
                    svc.connect_with_policy(&code, opts, ui, ClipboardMode::Events)
                        .await
                }
                Destination::Lan(addr) => {
                    svc.connect_lan_with_policy(&addr.to_string(), opts, ui, ClipboardMode::Events)
                        .await
                }
            };
            match result {
                Ok(info) => out.reply(id, serde_json::to_value(info).map_err(Problem::failed)),
                Err(failure) => {
                    if let Some(id) = id {
                        let _ = out.json(&Out::ConnectionFailed { id, err: failure });
                    }
                }
            }
        });
    }

    fn handle(&mut self, text: &str) {
        let req: Request = match serde_json::from_str(text) {
            Ok(r) => r,
            Err(e) => {
                debug!("bad message from the console: {e}");
                // 能认出 id 的话告诉控制台，免得它一直等
                #[derive(Deserialize)]
                struct Id {
                    id: Option<u32>,
                }
                if let Ok(Id { id }) = serde_json::from_str(text) {
                    self.out.reply(id, Err(Problem::failed(e)));
                }
                return;
            }
        };
        if self.tasks.reject_if_busy(&req, &self.out) {
            return;
        }
        let result = match req.call {
            Call::AppInfo => Ok(self.info.clone()),
            // A LAN-only ControllerService could interpret a "code" as an
            // address. Never pass it client input through the relay API.
            Call::Connect { .. } | Call::WatchDevices { .. } if self.lan_only => {
                Err(Problem::failed("relay connections are disabled"))
            }
            Call::WatchDevices {
                generation,
                devices,
            } => {
                let out = self.out.clone();
                self.svc
                    .watch_devices(generation, devices, move |snapshot| {
                        let _ = out.json(&Out::DevicePresence(snapshot));
                    })
                    .map(|()| Value::Null)
            }
            Call::Connect { code, ch, opts } => {
                return self.connect(req.id, Destination::Relay(code), ch, opts);
            }
            Call::ConnectLan { address, ch, opts } => {
                let Some(addr) = self.lan.allowed(&address) else {
                    return self
                        .out
                        .reply(req.id, Err(Problem::failed("LAN target not allowed")));
                };
                if opts.resume.is_some() {
                    return self
                        .out
                        .reply(req.id, Err(Problem::failed("unexpected relay token")));
                }
                return self.connect(req.id, Destination::Lan(addr), ch, opts);
            }
            Call::Ping => Ok(Value::Null),
            Call::OfferFiles { sid, offer, items } => {
                let files = ConsoleFiles {
                    link: self.local.clone(),
                    sid,
                    offer,
                    items,
                    known: Mutex::default(),
                };
                self.svc
                    .offer_files(sid, Arc::new(files))
                    .map(|()| Value::Null)
            }
            Call::FileListed {
                req: r,
                entries,
                error,
            } => {
                self.local.reply(
                    r,
                    Reply::Listed(match error {
                        Some(e) => Err(e),
                        None => Ok(entries),
                    }),
                );
                return;
            }
            Call::RemoteList {
                sid,
                clip,
                path,
                recursive,
            } => {
                let offer = match self.svc.remote_files(sid, clip) {
                    Ok(o) => o,
                    Err(e) => return self.out.reply(req.id, Err(e)),
                };
                let out = self.out.clone();
                self.tasks.files.spawn(async move {
                    out.listed(req.id, offer.list(&path, recursive).await);
                });
                return;
            }
            Call::RemoteRead {
                sid,
                clip,
                file,
                req: r,
                path,
                size,
                mtime,
                offset,
                len,
            } => {
                let opened = match self.remote.get(&(sid, file)) {
                    Some(f) => f.clone(),
                    None => {
                        let Ok(offer) = self.svc.remote_files(sid, clip) else {
                            return self.out.file(r, Err(FileError::Expired));
                        };
                        let f = Arc::new(tokio::sync::Mutex::new(offer.open(path, size, mtime)));
                        self.remote.insert((sid, file), f.clone());
                        f
                    }
                };
                let out = self.out.clone();
                self.tasks.files.spawn(async move {
                    let mut f = opened.lock().await;
                    f.seek(offset);
                    let mut buf = vec![0u8; len.min(FILE_CHUNK) as usize];
                    let mut got = 0;
                    while got < buf.len() {
                        match f.read(&mut buf[got..]).await {
                            Ok(0) => break,
                            Ok(n) => got += n,
                            Err(e) => return out.file(r, Err(e)),
                        }
                    }
                    out.file(r, Ok(&buf[..got]));
                });
                return;
            }
            Call::RemoteClose { sid, file } => {
                self.remote.remove(&(sid, file));
                Ok(Value::Null)
            }
            Call::Session(c) => self.svc.command(c).map(|()| Value::Null),
        };
        self.out.reply(req.id, result);
    }
}

#[cfg(test)]
mod tests;
