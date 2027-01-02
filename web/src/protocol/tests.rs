use super::*;
use airhand_proto::session::{Codec, InputEvent, QualitySettings};
use serde_json::json;
use std::convert::Infallible;
use std::pin::Pin;
use std::task::{Context, Poll};

/// 前端（web/ui/src/lib/ack.ts 的 ackMessage）发的二进制确认
#[test]
fn binary_acks() {
    assert_eq!(
        parse_ack(&[1, 3, 0, 0, 0, 0x2a, 1, 0, 0, 2]),
        Some((3, 2, 298))
    );
    // 第 0 路可以不写
    assert_eq!(
        parse_ack(&[1, 3, 0, 0, 0, 0x2a, 1, 0, 0]),
        Some((3, 0, 298))
    );
    assert_eq!(parse_ack(&[2, 3, 0, 0, 0, 0x2a, 1, 0, 0]), None);
    assert_eq!(parse_ack(&[2, 3, 0, 0, 0, 0x2a, 1, 0, 0, 0]), None);
    assert_eq!(parse_ack(&[1, 3, 0, 0, 0, 0x2a, 1, 0, 0, 0, 0]), None);
    assert_eq!(parse_ack(&[1, 3, 0, 0, 0]), None);
    assert_eq!(parse_ack(&[]), None);
}

/// 前端（web/ui/src/lib/media.ts 的 micMessage）发的麦克风声音包：不拷贝，取后面的部分
#[test]
fn binary_mic_packets() {
    let b = Bytes::from_static(&[2, 3, 1, 0, 0, 9, 8, 7]);
    let (sid, packet) = parse_mic(&b).unwrap();
    assert_eq!((sid, &packet[..]), (259, &[9u8, 8, 7][..]));
    assert_eq!(packet.as_ptr(), b[5..].as_ptr());
    assert_eq!(
        parse_mic(&Bytes::from_static(&[2, 3, 0, 0, 0]))
            .unwrap()
            .1
            .len(),
        0
    );
    assert!(parse_mic(&Bytes::from_static(&[2, 3, 0, 0])).is_none());
    assert!(parse_mic(&Bytes::from_static(&[1, 3, 0, 0, 0, 1, 0, 0, 0])).is_none());
    assert!(parse_mic(&Bytes::new()).is_none());
}

#[test]
fn binary_camera_packets() {
    let b = Bytes::from_static(&[4, 3, 1, 0, 0, 7, 2, 0, 0, 0xff, 0xd8, 0xff, 0xd9]);
    let (sid, generation, jpeg) = parse_camera(&b).unwrap();
    assert_eq!((sid, generation), (259, 519));
    assert_eq!(jpeg, b.slice(9..));
    assert!(parse_camera(&b.slice(..9)).is_none());
    assert!(parse_camera(&b.slice(1..)).is_none());
}

/// 剪贴板里的文件的内容：控制台发来的 `3u8 | req | 错误 | 数据`，发给控制台的 `FILE_CHANNEL | req | 错误 | 数据`
#[test]
fn binary_file_data() {
    let b = Bytes::from_static(&[3, 7, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 1, 2]);
    let (req, data) = parse_file(&b).unwrap();
    assert_eq!((req, data.unwrap().as_ref()), (7, &[1u8, 2][..]));
    let b = Bytes::from_static(&[3, 7, 0, 0, 0, 4, 0, 0, 0]);
    assert_eq!(parse_file(&b).unwrap().1, Err(FileError::TooLarge));
    assert!(parse_file(&Bytes::from_static(&[3, 7, 0, 0, 0])).is_none());
    let m = file_message(9, Ok(b"ab"));
    assert_eq!(
        &m[..],
        [
            0xff, 0xff, 0xff, 0xff, 9, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, b'a', b'b'
        ]
    );
    let m = file_message(9, Err(FileError::Changed));
    assert_eq!(&m[8..], [2, 0, 0, 0]);
}

fn json_message(m: Message) -> Value {
    let Message::Text(text) = m else {
        panic!("{m:?}")
    };
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn connection_and_file_limits_are_independent_and_reply_in_kind() {
    let (out, mut rx) = Outbox::channel(8, 1024);
    let mut tasks = ConsoleTasks::default();
    let request = |s| serde_json::from_str::<Request>(s).unwrap();
    let connect =
        request(r#"{"id":1,"cmd":"connect","mode":{"kind":"desktop"},"code":"123456","ch":1}"#);
    let lan = request(
        r#"{"id":4,"cmd":"connectLan","mode":{"kind":"terminal"},"address":"10.0.0.1:4434","ch":2}"#,
    );
    let list = request(r#"{"id":2,"cmd":"remoteList","sid":1,"clip":2,"path":["d"]}"#);
    let read = request(
        r#"{"cmd":"remoteRead","sid":1,"clip":2,"file":3,"req":17,"path":["x"],"size":8,"offset":0,"len":8}"#,
    );
    let close = request(r#"{"cmd":"remoteClose","sid":1,"file":3}"#);

    for _ in 0..MAX_FILE_REQUESTS {
        assert!(!tasks.reject_if_busy(&list, &out));
        assert!(!tasks.reject_if_busy(&read, &out));
        tasks.files.spawn(std::future::pending());
    }
    assert!(tasks.reject_if_busy(&list, &out));
    assert!(tasks.reject_if_busy(&read, &out));
    assert!(!tasks.reject_if_busy(&close, &out));
    assert_eq!(
        json_message(rx.try_recv().unwrap().message),
        json!({"type":"reply","id":2,"ok":{"entries":[],"error":"busy"}})
    );
    let Message::Binary(data) = rx.try_recv().unwrap().message else {
        panic!()
    };
    assert_eq!(data, file_message(17, Err(FileError::Busy)));

    for _ in 0..MAX_CONNECTING {
        assert!(!tasks.reject_if_busy(&connect, &out));
        tasks.connecting.spawn(std::future::pending());
    }
    assert!(tasks.reject_if_busy(&connect, &out));
    assert!(tasks.reject_if_busy(&lan, &out));
    assert_eq!(
        json_message(rx.try_recv().unwrap().message),
        json!({"type":"reply","id":1,"err":{"kind":"failed","detail":"too many pending connections"}})
    );
    assert_eq!(json_message(rx.try_recv().unwrap().message)["id"], 4);
    tasks.files.shutdown().await;
    assert!(!tasks.reject_if_busy(&read, &out));
    assert!(!tasks.reject_if_busy(&list, &out));
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn completed_tasks_are_reaped_without_another_console_message() {
    use futures_util::{FutureExt, stream};
    let mut tasks = ConsoleTasks::default();
    let files: Vec<_> = (0..MAX_FILE_REQUESTS)
        .map(|_| tasks.files.spawn(async {}))
        .collect();
    let connecting = tasks.connecting.spawn(async {});
    let mut idle = stream::pending::<()>();
    {
        // 同一次等待中任务陆续完成，没有收到任何命令，也没有重开等待。
        let mut next = std::pin::pin!(tasks.next_message(&mut idle));
        assert!(next.as_mut().now_or_never().is_none());
        while !connecting.is_finished() || files.iter().any(|f| !f.is_finished()) {
            tokio::task::yield_now().await;
        }
        assert!(next.as_mut().now_or_never().is_none());
    }
    assert!(tasks.files.is_empty());
    assert!(tasks.connecting.is_empty());
}

#[tokio::test]
async fn lost_task_fails_the_reader_instead_of_leaving_a_missing_reply() {
    let mut tasks = ConsoleTasks::default();
    tasks.files.spawn(std::future::pending()).abort();
    let mut idle = futures_util::stream::pending::<()>();
    let error = tokio::time::timeout(Duration::from_secs(1), tasks.next_message(&mut idle))
        .await
        .unwrap()
        .unwrap_err();
    let error = error.downcast::<tokio::task::JoinError>().unwrap();
    assert!(error.is_cancelled());
}

#[tokio::test]
async fn closing_console_cancels_both_kinds_of_tasks() {
    let mut tasks = ConsoleTasks::default();
    let (tx, mut rx) = mpsc::channel::<()>(1);
    let wait = |tx: mpsc::Sender<()>| async move {
        tx.send(()).await.unwrap();
        tx.closed().await;
    };
    tasks.connecting.spawn(wait(tx.clone()));
    tasks.files.spawn(wait(tx));
    rx.recv().await.unwrap();
    rx.recv().await.unwrap();
    drop(tasks);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap(),
        None
    );
}

#[test]
fn closing_local_link_wakes_waiters_and_rejects_new_calls() {
    let (out, _rx) = Outbox::channel(1, 1024);
    let link = LocalLink {
        out,
        pending: Mutex::default(),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    link.pending.lock().unwrap().replies.insert(1, tx);
    link.close();
    assert!(matches!(
        rx.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Disconnected)
    ));
    assert!(link.call(|_| panic!("closed")).is_none());
}

#[test]
fn upload_requests_cannot_reuse_reply_ids() {
    let (out, _rx) = Outbox::channel(1, 1024);
    let link = LocalLink {
        out,
        pending: Mutex::default(),
    };
    link.pending.lock().unwrap().next = u32::MAX;
    assert!(link.call(|_| panic!("reused request id")).is_none());
}

/// 被控端来取控制台这边复制的文件：服务问控制台（fileList、fileRead），控制台的回答交给在等的
#[test]
fn console_files_ask_the_console() {
    let (out, mut rx) = Outbox::channel(16, 1 << 20);
    let link = Arc::new(LocalLink {
        out,
        pending: Mutex::default(),
    });
    let mut msg = json!({
        "cmd": "offerFiles", "sid": 7,
        "items": [{ "path": ["d"], "kind": "dir", "size": 0, "mtime": null }]
    });
    assert!(serde_json::from_value::<Request>(msg.clone()).is_err());
    msg["offer"] = json!(31);
    let req: Request = serde_json::from_value(msg).unwrap();
    let Call::OfferFiles { sid, offer, items } = req.call else {
        panic!()
    };
    let files = Arc::new(ConsoleFiles {
        link: link.clone(),
        sid,
        offer,
        items,
        known: Mutex::default(),
    });
    let f = files.clone();
    let worker = std::thread::spawn(move || {
        let listed = f.read_dir(&["d".to_string()]).unwrap();
        assert_eq!(listed[0].name(), "x.txt");
        let (mut r, e) = f.open(&["d".into(), "x.txt".into()], 1).unwrap();
        assert_eq!(e.size, 5);
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut r, &mut out).unwrap();
        out
    });
    let next = |rx: &mut mpsc::Receiver<Queued>| json_message(rx.blocking_recv().unwrap().message);
    let m = next(&mut rx);
    assert_eq!(
        m,
        json!({"type":"fileList","sid":7,"offer":31,"req":1,"path":["d"]})
    );
    let req: Request = serde_json::from_value(json!({
        "cmd": "fileListed", "req": m["req"],
        "entries": [{ "path": ["x.txt"], "kind": "file", "size": 5, "mtime": null }]
    }))
    .unwrap();
    let Call::FileListed {
        req: r, entries, ..
    } = req.call
    else {
        panic!()
    };
    link.reply(r, Reply::Listed(Ok(entries)));
    let m = next(&mut rx);
    assert_eq!(
        m,
        json!({
            "type":"fileRead", "sid":7, "offer":31, "req":2,
            "path":["d","x.txt"], "offset":1, "len":4
        })
    );
    link.reply(
        m["req"].as_u64().unwrap() as u32,
        Reply::Data(Ok(Bytes::from_static(b"ello"))),
    );
    assert_eq!(worker.join().unwrap(), b"ello");
}

#[test]
fn video_packets_pass_through_in_order_with_headers_and_payloads_intact() {
    use airhand_proto::media::{VideoHeader, frame};
    let (out, mut rx) = Outbox::channel(2, 1024);
    let ui = ConsoleUi {
        ch: 0x01020304,
        out,
    };
    let frames = [(0, Codec::Riv), (1, Codec::H264)].map(|(stream, codec)| {
        let h = VideoHeader {
            seq: 42,
            stream,
            codec,
            reference: Some(40),
            ..Default::default()
        };
        frame(&h.encode(), &[&[stream, 0xff, 0x80]])
    });
    for frame in &frames {
        // 控制端已解密并去掉媒体包的四字节长度前缀。
        ui.packet(frame[4..].to_vec()).unwrap();
    }
    for frame in frames {
        let Message::Binary(b) = rx.try_recv().unwrap().message else {
            panic!()
        };
        assert_eq!(&b[..4], &[4, 3, 2, 1]);
        assert_eq!(&b[4..], &frame[4..]);
    }
}

#[tokio::test]
async fn media_envelope_reuses_the_decrypted_buffer() {
    let (out, mut rx) = Outbox::channel(1, 1024);
    let ui = ConsoleUi { ch: 7, out };
    let mut packet = Vec::with_capacity(3 + airhand_proto::handshake::SEAL_OVERHEAD);
    packet.extend_from_slice(&[1, 2, 3]);
    let ptr = packet.as_ptr();
    ui.packet(packet).unwrap();
    let Message::Binary(bytes) = rx.recv().await.unwrap().message else {
        panic!()
    };
    assert_eq!(bytes.as_ref(), &[7, 0, 0, 0, 1, 2, 3]);
    assert_eq!(bytes.as_ptr(), ptr);
}

#[tokio::test]
async fn outbox_limits_bytes_and_releases_budget_on_drop() {
    let (out, mut rx) = Outbox::channel(8, 10);
    let six = || Message::Binary(Bytes::from_static(b"123456"));
    out.push(six()).unwrap();
    assert!(out.push(six()).is_err());
    drop(rx.recv().await);
    out.push(six()).unwrap();
}

#[test]
fn parse_requests() {
    assert!(
        serde_json::from_value::<Request>(json!({
            "cmd":"connect", "code":"123456", "ch":3, "mode":{"kind":"desktop"}, "viewOnly":true
        }))
        .is_err()
    );
    let r: Request = serde_json::from_value(json!({
            "id": 7, "cmd": "connect", "code": "123 456", "ch": 3, "audio": true,
            "mode": {"kind":"desktop"},
            "route": "preferDirect",
            "settings": { "fps": 60, "bitrateKbps": 8000, "maxShort": 1080, "adaptive": true, "codec": "av1" }
        }))
        .unwrap();
    assert_eq!(r.id, Some(7));
    let Call::Connect { code, ch, opts } = r.call else {
        panic!("{:?}", r.call)
    };
    assert_eq!((code.as_str(), ch), ("123 456", 3));
    assert_eq!(
        opts.route,
        airhand_proto::handshake::RoutePolicy::PreferDirect
    );
    assert_eq!(
        (opts.resume, opts.host_key, opts.pairing),
        (None, None, None)
    );
    assert_eq!(
        opts.settings,
        QualitySettings {
            fps: 60,
            bitrate_kbps: 8000,
            max_short: 1080,
            adaptive: true,
            codec: Codec::AV1,
            draw_cursor: false,
            video_paused: false,
            riv_video_mask: 0,
        }
    );
    assert!(opts.audio);

    // 重连：带上凭证。和 Android 共用的连接选项样例
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../crates/airhand-link/tests/protocol.json"
    ))
    .unwrap();
    let mut connect = fixture["connectOptions"].clone();
    connect["id"] = json!(8);
    connect["cmd"] = json!("connect");
    connect["code"] = json!("123456");
    connect["ch"] = json!(4);
    let r: Request = serde_json::from_value(connect).unwrap();
    let Call::Connect { opts, .. } = r.call else {
        panic!("{:?}", r.call)
    };
    assert_eq!(
        opts,
        serde_json::from_value::<ConnectOptions>(fixture["connectOptions"].clone()).unwrap()
    );
    assert!(opts.resume.is_some() && opts.host_key.is_some() && opts.pairing.is_some());

    // 不带 id：不回复
    let r: Request = serde_json::from_value(json!({
            "cmd": "input", "sid": 1,
            "events": [{ "type": "mouseMove", "x": 0.5, "y": 0.25 }, { "type": "mouseDelta", "dx": -2, "dy": 3 }, { "type": "releaseAll" }]
        }))
        .unwrap();
    assert_eq!(r.id, None);
    let Call::Session(Command::Input { sid: 1, events }) = r.call else {
        panic!("{:?}", r.call)
    };
    assert_eq!(
        events,
        vec![
            InputEvent::MouseMove {
                x: 0.5,
                y: 0.25,
                stream: 0
            },
            InputEvent::MouseDelta { dx: -2, dy: 3 },
            InputEvent::ReleaseAll
        ]
    );

    let r: Request = serde_json::from_str(r#"{"id":1,"cmd":"appInfo"}"#).unwrap();
    assert!(matches!(r.call, Call::AppInfo));
    let r: Request = serde_json::from_str(r#"{"cmd":"ack","sid":2,"seq":99}"#).unwrap();
    assert!(matches!(
        r.call,
        Call::Session(Command::Ack {
            sid: 2,
            seq: 99,
            stream: 0
        })
    ));
    let r: Request = serde_json::from_str(r#"{"id":4,"cmd":"ping"}"#).unwrap();
    assert!(matches!(r.call, Call::Ping));
    let r: Request = serde_json::from_value(json!({
        "cmd": "watchDevices", "generation": 9, "devices": [{"code": 123456, "resume": vec![7; 16]}]
    }))
    .unwrap();
    assert!(
        matches!(r.call, Call::WatchDevices { generation: 9, devices }
            if devices == [WatchedDevice { code: 123456, resume: [7; 16] }])
    );
    assert!(serde_json::from_str::<Request>(r#"{"id":1,"cmd":"nope"}"#).is_err());

    // 和 Android 共用的命令样例
    for c in fixture["commands"].as_array().unwrap() {
        let mut with_id = c.clone();
        with_id["id"] = json!(9);
        let r: Request = serde_json::from_value(with_id).unwrap_or_else(|e| panic!("{c}: {e}"));
        assert_eq!(r.id, Some(9));
        assert!(matches!(r.call, Call::Session(_)), "{c}");
    }
}

/// 前端（web/ui/src/lib/console.ts）依赖这个 JSON 形状
#[test]
fn output_shape() {
    let v = |o: &Out| serde_json::to_value(o).unwrap();
    assert_eq!(
        v(&Out::Reply {
            id: 1,
            ok: Some(Value::Null),
            err: None
        }),
        json!({ "type": "reply", "id": 1, "ok": null })
    );
    assert_eq!(
        v(&Out::Reply {
            id: 2,
            ok: None,
            err: Some(Problem::CodeNotFound)
        }),
        json!({ "type": "reply", "id": 2, "err": { "kind": "codeNotFound" } })
    );
    assert_eq!(
        v(&Out::Server {
            server: "a:4433",
            state: &ServerState::Connected,
            lan_targets: None,
        }),
        json!({ "type": "server", "server": "a:4433", "state": { "state": "connected" } })
    );
    assert_eq!(
        v(&Out::Event {
            ch: 3,
            event: &SessionEvent::Clipboard { text: "x".into() }
        }),
        json!({ "type": "event", "ch": 3, "event": { "type": "clipboard", "text": "x" } })
    );
    assert_eq!(
        v(&Out::HostOnline { code: 123_456 }),
        json!({ "type": "hostOnline", "code": 123_456 })
    );
    assert_eq!(
        v(&Out::DevicePresence(&DevicePresence {
            generation: 9,
            online: vec![123_456],
            offline: vec![654_321],
        })),
        json!({ "type": "devicePresence", "generation": 9, "online": [123456], "offline": [654321] })
    );
}

/// 内存里的 WebSocket：测试往 `tx` 里放控制台发的，从 `rx` 里取服务发的
struct Pipe {
    rx: mpsc::UnboundedReceiver<Message>,
    tx: mpsc::UnboundedSender<Message>,
}

impl Stream for Pipe {
    type Item = Result<Message, Infallible>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx).map(|m| m.map(Ok))
    }
}

impl Sink<Message> for Pipe {
    type Error = Infallible;
    fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }
    fn start_send(self: Pin<&mut Self>, m: Message) -> Result<(), Infallible> {
        let _ = self.tx.send(m);
        Ok(())
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }
    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }
}

/// 一条连接从头到尾：先告诉控制台服务器的状态，命令按顺序回复，坏消息能认出 id 的也回复，关闭时 serve 返回
#[tokio::test]
async fn serves_a_console() {
    let (to_console, mut from_service) = mpsc::unbounded_channel();
    let (to_service, from_console) = mpsc::unbounded_channel();
    let pipe = Pipe {
        rx: from_console,
        tx: to_console,
    };
    // 无效端口：解析地址就失败，不会发出网络请求。
    let link = Arc::new(LinkConfig::new("127.0.0.1:invalid", "", "test", "test").unwrap());
    let served = tokio::spawn(serve(pipe, link, Identity::generate(), Arc::default()));
    assert_eq!(
        json_message(from_service.recv().await.unwrap()),
        json!({ "type": "server", "server": "127.0.0.1:invalid", "state": { "state": "connecting" } })
    );
    to_service.send(Message::Ping(Bytes::new())).unwrap();
    to_service.send(Message::Pong(Bytes::new())).unwrap();
    for m in [
        r#"{"id":1,"cmd":"appInfo"}"#,
        r#"{"id":2,"cmd":"ping"}"#,
        r#"{"id":3,"cmd":"keyframe","sid":9}"#,
        r#"{"id":4,"cmd":"nope"}"#,
        r#"{"cmd":"input","sid":9,"events":[]}"#,
        r#"{"id":5,"cmd":"ping"}"#,
        r#"{"id":6,"cmd":"remoteList","sid":9,"clip":1,"path":["d"]}"#,
        r#"{"cmd":"remoteRead","sid":9,"clip":1,"file":3,"req":42,"path":["x"],"size":8,"offset":0,"len":8}"#,
        r#"{"id":7,"cmd":"connect","mode":{"kind":"desktop"},"code":"123456","ch":1}"#,
    ] {
        to_service.send(Message::Text(m.into())).unwrap();
    }
    to_service
        .send(Message::Binary(Bytes::from_static(&[
            1, 9, 0, 0, 0, 1, 0, 0, 0,
        ])))
        .unwrap();
    let mut replies = Vec::new();
    let mut file = None;
    while replies.len() < 7 || file.is_none() {
        let m = match from_service.recv().await.unwrap() {
            Message::Binary(data) => {
                assert!(file.replace(data).is_none());
                continue;
            }
            m => json_message(m),
        };
        if m["type"] == "reply" {
            replies.push(m);
        }
    }
    // 读不到公告仍按 req 返回二进制错误。
    assert_eq!(file, Some(file_message(42, Err(FileError::Expired))));
    assert_eq!(
        replies[0],
        json!({ "type": "reply", "id": 1, "ok": {
                "version": env!("CARGO_PKG_VERSION"),
                "server": "127.0.0.1:invalid",
                "pinned": false,
                "hostname": "test"
            } })
    );
    assert_eq!(replies[1], json!({ "type": "reply", "id": 2, "ok": null }));
    assert_eq!(
        replies[2],
        json!({ "type": "reply", "id": 3, "err": { "kind": "noSession" } })
    );
    assert_eq!(
        (&replies[3]["id"], &replies[3]["err"]["kind"]),
        (&json!(4), &json!("failed"))
    );
    // 不带 id 的输入没有回复
    assert_eq!(replies[4], json!({ "type": "reply", "id": 5, "ok": null }));
    assert_eq!(
        replies[5],
        json!({ "type": "reply", "id": 6, "err": { "kind": "noSession" } })
    );
    assert_eq!(
        replies[6],
        json!({ "type": "reply", "id": 7, "err": {
            "kind": "notConnected", "recovery": { "action": "after", "delayMs": 1000, "failures": 1 }
        } })
    );
    to_service.send(Message::Close(None)).unwrap();
    served.await.unwrap().unwrap();
}

#[tokio::test]
async fn lan_policy_is_enforced_before_any_dial_including_legacy_calls() {
    for (lan_only, enabled) in [(false, false), (false, true), (true, true)] {
        let (to_console, mut from_service) = mpsc::unbounded_channel();
        let (to_service, from_console) = mpsc::unbounded_channel();
        let pipe = Pipe {
            rx: from_console,
            tx: to_console,
        };
        let link = if lan_only {
            LinkConfig::lan(airhand_link::lan::DEFAULT_PORT, "test", "test")
        } else {
            LinkConfig::new("127.0.0.1:invalid", "", "test", "test").unwrap()
        };
        let allow = LanAllow::parse(if enabled {
            "10.1.2.3:4434,[fd00::1]:4444"
        } else {
            ""
        })
        .unwrap();
        let served = tokio::spawn(serve(
            pipe,
            Arc::new(link),
            Identity::generate(),
            Arc::new(allow),
        ));
        let first = json_message(from_service.recv().await.unwrap());
        if enabled {
            assert_eq!(
                first["lanTargets"],
                json!(["10.1.2.3:4434", "[fd00::1]:4444"])
            );
        } else {
            assert!(first.get("lanTargets").is_none());
        }
        let denied = json!({"kind":"failed","detail":"LAN target not allowed"});
        let mut cases = vec![
            (
                json!({"cmd":"connectLan","address":"10.1.2.3:1234"}),
                denied.clone(),
            ),
            (
                json!({"cmd":"connectLan","address":"host.lan:4434"}),
                denied.clone(),
            ),
        ];
        if lan_only {
            for code in ["123456", "10.1.2.3:4434", "127.0.0.1:80"] {
                cases.push((
                    json!({"cmd":"connect","code":code}),
                    json!({"kind":"failed","detail":"relay connections are disabled"}),
                ));
            }
        }
        if enabled {
            cases.push((
                json!({"cmd":"connectLan","address":"10.1.2.3","resume":vec![7;16]}),
                json!({"kind":"failed","detail":"unexpected relay token"}),
            ));
            // The real LAN policy requests pairing before network I/O,
            // including when the service's relay is unavailable.
            cases.push((
                json!({"cmd":"connectLan","address":"10.1.2.3"}),
                json!({"kind":"pairingRequired","recovery":{"action":"stop"}}),
            ));
            cases.push((
                json!({"cmd":"connectLan","address":"[fd00::1]:4444","pairing":"1"}),
                json!({"kind":"pairingFailed","recovery":{"action":"stop"}}),
            ));
        } else {
            cases.push((
                json!({"cmd":"connectLan","address":"10.1.2.3:4434"}),
                denied,
            ));
        }
        for (mut call, expected) in cases {
            call["id"] = json!(1);
            call["ch"] = json!(2);
            call["mode"] = json!({"kind":"desktop"});
            to_service
                .send(Message::Text(call.to_string().into()))
                .unwrap();
            let reply = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    let msg = json_message(from_service.recv().await.unwrap());
                    if msg["type"] == "reply" {
                        break msg;
                    }
                }
            })
            .await
            .unwrap();
            assert_eq!(reply["err"], expected, "{call}");
        }
        to_service.send(Message::Close(None)).unwrap();
        served.await.unwrap().unwrap();
    }
}
