use super::*;
use airhand_link::ServerState;
use airhand_link::host::{Gate, HostEvents, queue};
use airhand_link::secure::Identity;
use airhand_proto::signal::Reclaim;
use registration::{Relay, Session, prepare};
use serde_json::{Value, json};
use tokio::sync::mpsc;

fn config(relays: Value) -> HostConfig {
    serde_json::from_value(json!({
        "name":"Pixel", "os":"Android", "version":"test", "relays":relays,
        "displays":[], "codecs":["h264","h265"], "input":false, "touch":true,
        "actions":["lockScreen"]
    }))
    .unwrap()
}

fn fake(host: &Host, server: &str, token: &str) -> Arc<Relay> {
    let cfg = config(json!([{ "server":server, "token":token }]));
    let prepared = prepare(&HashMap::new(), &cfg.relays, &cfg.name, &cfg.os).unwrap();
    let relay = Relay::new(host.shared.clone(), &prepared[0]);
    relay.server(ServerState::Connected);
    relay
}

pub(super) fn test_session() -> (Arc<Host>, Arc<Session>) {
    let (host, _) = Host::capture(config(json!([])));
    let relay = fake(&host, "home:1", "home");
    (host, relay.session().unwrap())
}

fn events(host: &Host) -> Vec<Value> {
    std::iter::from_fn(|| host.poll_event(Duration::ZERO))
        .map(|e| serde_json::from_str(&e).unwrap())
        .collect()
}

#[test]
fn native_config_and_scoped_commands() {
    let cfg = config(json!([{
        "server":"home:1", "token":"home", "fingerprint":"",
        "trust":{"server":"home:1","fp":"ab".repeat(32)},
        "identity":"01".repeat(32),
        "reclaim":{"code":123456,"secret":"00112233445566778899aabbccddeeff"},
        "pairing":{"code":"482913","locked":false,"paired":[{"key":"ab".repeat(32),"name":"PC","since":1}]}
    }]));
    assert_eq!(cfg.name, "Pixel");
    assert_eq!(cfg.codecs, [Codec::H264, Codec::H265]);
    assert!(cfg.touch);
    assert_eq!(cfg.actions, [SystemAction::LockScreen]);
    let (host, rows) = Host::capture(cfg);
    let prepared = prepare(&HashMap::new(), &rows, "Pixel", "Android").unwrap();
    let home = Relay::new(host.shared.clone(), &prepared[0]);
    assert!(home.is_known(&[0xab; 32]));
    let startup = events(&host);
    assert_eq!(startup.len(), 1);
    assert_eq!(startup[0]["state"]["code"], "482913");
    assert_eq!(startup[0]["server"], "home:1");
    assert_eq!(startup[0]["token"], "home");
    for op in [
        r#"{"op":"kickAll"}"#,
        r#"{"op":"newCode","server":"home:1","token":"home"}"#,
        r#"{"op":"permissions","input":true}"#,
        r#"{"op":"capture","failure":null}"#,
        r#"{"op":"audio","failure":"no RECORD_AUDIO permission"}"#,
        r#"{"op":"clipboard","server":"home:1","token":"home","text":"hi"}"#,
        r#"{"op":"offerFiles","server":"home:1","token":"home","files":[]}"#,
        r#"{"op":"encoder","info":{"codec":"h264","name":"c2.qti.avc.encoder","hardware":true,"width":1080,"height":2400}}"#,
        r#"{"op":"displays","displays":[]}"#,
        r#"{"op":"newPairingCode","server":"home:1","token":"home"}"#,
        r#"{"op":"forgetPaired","server":"home:1","token":"home"}"#,
    ] {
        serde_json::from_str::<Op>(op).unwrap_or_else(|e| panic!("{op}: {e}"));
    }
}

#[test]
fn invalid_or_cross_address_credentials_never_become_fresh_registrations() {
    assert!(Host::start(config(json!([]))).is_err());
    for rows in [
        json!([{"server":"home:1","token":"one"}, {"server":"HOME.:01","token":"two"}]),
        json!([{"server":"home:1","token":"one"}, {"server":"work:1","token":"one"}]),
        json!([{"server":"home:1","token":"one","identity":"01".repeat(32)},
               {"server":"work:1","token":"two","identity":"01".repeat(32)}]),
        json!([{"server":"home:1","token":"one","identity":"bad"}]),
        json!([{"server":"home:1","token":"one","trust":{"server":"work:1","fp":"ab".repeat(32)}}]),
        json!([{"server":"home:1","token":"one","trust":{"server":"home:1","fp":""}}]),
        json!([{"server":"home:1","token":"one","reclaim":{"code":123456,"secret":"aa".repeat(16)}}]),
        json!([{"server":"home:1","token":"one","fingerprint":"ab".repeat(32),"reclaim":{"code":123456,"secret":"bad"}}]),
        json!([{"server":"home:1","token":"one","pairing":{"code":"x","locked":true,"paired":[]}}]),
        json!(
            (0..17)
                .map(|i| json!({"server":format!("r{i}:1"),"token":i.to_string()}))
                .collect::<Vec<_>>()
        ),
    ] {
        assert!(prepare(&HashMap::new(), &config(rows).relays, "phone", "test").is_err());
    }
}

#[test]
fn lan_is_one_additional_registration_not_a_relay() {
    let lan = json!({"server":"lan","lanPort":4434,"token":"local"});
    let mut rows = (0..16)
        .map(|i| json!({"server":format!("r{i}:1"),"token":i.to_string()}))
        .collect::<Vec<_>>();
    rows.push(lan.clone());
    let cfg = config(json!(rows));
    let prepared = prepare(&HashMap::new(), &cfg.relays, &cfg.name, &cfg.os).unwrap();
    assert_eq!(prepared.len(), 17);
    assert!(prepared.last().unwrap().link.is_lan());

    for rows in [
        json!([{"server":"lan","token":"local"}]),
        json!([{"server":"lan","lanPort":0,"token":"local"}]),
        json!([{"server":"home:1","lanPort":4434,"token":"home"}]),
        json!([lan, {"server":"lan","lanPort":4435,"token":"other"}]),
        json!([lan, {"server":"home:1","token":"local"}]),
        json!([{"server":"lan","lanPort":4434,"token":"local","identity":"01".repeat(32)},
               {"server":"home:1","token":"home","identity":"01".repeat(32)}]),
        json!([{"server":"lan","lanPort":4434,"token":"local","fingerprint":"ab".repeat(32)}]),
        json!([{"server":"lan","lanPort":4434,"token":"local","trust":{"server":"lan","fp":"ab".repeat(32)}}]),
        json!([{"server":"lan","lanPort":4434,"token":"local","reclaim":{"code":123456,"secret":"aa".repeat(16)}}]),
    ] {
        assert!(prepare(&HashMap::new(), &config(rows).relays, "phone", "test").is_err());
    }
    for port in [json!(-1), json!(65536), json!("4434")] {
        let mut row = lan.clone();
        row["lanPort"] = port;
        assert!(serde_json::from_value::<RelayConfig>(row).is_err());
    }
}

#[test]
fn lan_events_are_scoped_and_addresses_are_canonical_socket_strings() {
    let (host, rows) = Host::capture(config(json!([{
        "server":"lan", "lanPort":4434, "token":"local", "identity":null, "pairing":null
    }])));
    let prepared = prepare(&HashMap::new(), &rows, "phone", "test").unwrap();
    let local = Relay::new(host.shared.clone(), &prepared[0]);
    local.server(ServerState::Connected);
    local.lan_addresses(vec![
        "192.168.1.2:4434".parse().unwrap(),
        "[fd00:0::1]:4434".parse().unwrap(),
    ]);
    local.lan_addresses(Vec::new());
    let got = events(&host);
    assert_eq!(got.len(), 5);
    for e in &got {
        assert_eq!(e["server"], "lan");
        assert_eq!(e["token"], "local");
    }
    assert_eq!(got[0]["type"], "identity");
    assert_eq!(got[0]["key"], crate::hex(local.identity().private()));
    assert_eq!(got[1]["type"], "pairing");
    assert_eq!(got[1]["state"], json!(local.pairing.state()));
    assert_eq!(got[2]["type"], "server");
    assert_eq!(got[2]["state"], json!({"state":"connected"}));
    assert_eq!(
        got[3],
        json!({"type":"lanAddresses","server":"lan","token":"local",
               "addresses":["192.168.1.2:4434","[fd00::1]:4434"]})
    );
    assert_eq!(got[4]["addresses"], json!([]));
}

#[test]
fn hot_lan_edits_preserve_the_gate_but_cannot_retarget_a_live_token() {
    let home = json!({"server":"127.0.0.1:1","token":"home"});
    // Reserve both ports; only the gate lifetime is under test here.
    let [socket, other] = [(); 2].map(|_| std::net::UdpSocket::bind("0.0.0.0:0").unwrap());
    let port = socket.local_addr().unwrap().port();
    let mut row = json!({"server":"lan","lanPort":port,"token":"local"});
    let host = Host::start(config(json!([home, row]))).unwrap();
    let relay = |server: &str| host.registrations.lock().unwrap()[server].relay.clone();
    let apply = |relays: Value| host.call(&json!({"op":"setRelays","relays":relays}).to_string());
    let local = relay("lan");
    let remote = relay("127.0.0.1:1");
    assert_ne!(local.identity().public(), remote.identity().public());
    let key = *Identity::generate().public();
    assert!(remote.begin_pairing().unwrap().complete(key, "PC"));
    assert!(!local.is_known(&key));
    for _ in 0..airhand_link::host::pairing::MAX_FAILURES {
        drop(local.begin_pairing().unwrap());
    }
    assert!(local.pairing.state().locked);
    assert!(!remote.pairing.state().locked);
    apply(json!([row, home])).unwrap();
    assert!(Arc::ptr_eq(&local, &relay("lan")));
    assert!(local.begin_pairing().is_none());
    assert!(
        host.call(r#"{"op":"newCode","server":"lan","token":"local"}"#)
            .is_err()
    );
    row["fingerprint"] = json!("ab".repeat(32));
    assert!(apply(json!([row])).is_err());
    row["fingerprint"] = json!("");
    row["lanPort"] = json!(other.local_addr().unwrap().port());
    assert!(apply(json!([row])).is_err());
    assert!(Arc::ptr_eq(&local, &relay("lan")));
    assert!(Arc::ptr_eq(&remote, &relay("127.0.0.1:1")));
    row["token"] = json!("next");
    row["identity"] = json!(crate::hex(local.identity().private()));
    row["pairing"] = json!(local.pairing.state());
    apply(json!([row, home])).unwrap();
    let next = relay("lan");
    assert!(!Arc::ptr_eq(&local, &next));
    assert_eq!(next.identity().public(), local.identity().public());
    assert!(next.begin_pairing().is_none());
    assert!(
        host.call(r#"{"op":"newPairingCode","server":"lan","token":"local"}"#)
            .is_err()
    );
    host.call(r#"{"op":"newPairingCode","server":"lan","token":"next"}"#)
        .unwrap();
    assert!(next.begin_pairing().is_some());
    apply(json!([home])).unwrap();
    assert!(next.begin_pairing().is_none());
    assert!(Arc::ptr_eq(&remote, &relay("127.0.0.1:1")));
    assert!(remote.is_known(&key));
}

#[test]
fn hot_edits_preserve_unchanged_gates_and_reject_stale_commands() {
    let home = json!({"server":"127.0.0.1:1","token":"one"});
    let work = json!({"server":"127.0.0.1:2","token":"two"});
    let host = Host::start(config(json!([home, work]))).unwrap();
    let relay = |server: &str| host.registrations.lock().unwrap()[server].relay.clone();
    let a = relay("127.0.0.1:1");
    let b = relay("127.0.0.1:2");
    let key = *Identity::generate().public();
    assert_ne!(a.identity().public(), b.identity().public());
    assert!(a.begin_pairing().unwrap().complete(key, "PC"));
    assert!(!b.is_known(&key));
    let apply = |relays: Value| host.call(&json!({"op":"setRelays","relays":relays}).to_string());
    assert!(apply(json!([home, {"server":"127.0.0.1:3","token":"two"}])).is_err());
    assert!(Arc::ptr_eq(&b, &relay("127.0.0.1:2")));
    apply(json!([work, home])).unwrap();
    assert!(Arc::ptr_eq(&a, &relay("127.0.0.1:1")));
    assert!(Arc::ptr_eq(&b, &relay("127.0.0.1:2")));
    assert!(
        host.call(r#"{"op":"kickAll","server":"127.0.0.1:1"}"#)
            .is_err()
    );
    assert!(host.call(r#"{"op":"forgetPaired"}"#).is_err());
    assert!(
        host.call(r#"{"op":"forgetPaired","server":"127.0.0.1:1","token":"two"}"#)
            .is_err()
    );
    assert!(a.is_known(&key));
    host.call(r#"{"op":"forgetPaired","server":"127.0.0.1:1","token":"one"}"#)
        .unwrap();
    assert!(!a.is_known(&key));
    apply(json!([home])).unwrap();
    assert!(b.begin_pairing().is_none());
    apply(json!([home, {"server":"127.0.0.1:2","token":"three"}])).unwrap();
    assert!(
        host.call(r#"{"op":"newCode","server":"127.0.0.1:2","token":"two"}"#)
            .is_err()
    );
    assert!(Arc::ptr_eq(&a, &relay("127.0.0.1:1")));
    host.stop();
    assert!(a.begin_pairing().is_none());
    assert!(apply(json!([home])).is_err());
}

#[tokio::test]
async fn independent_codes_and_sessions_share_a_single_capture_lifetime() {
    let (host, one) = test_session();
    let work = fake(&host, "work:2", "work");
    let two = work.session().unwrap();
    assert_ne!(one.id, two.id);
    assert!(Arc::ptr_eq(&one.relay.shared, &two.relay.shared));
    events(&host);
    for (session, byte) in [(&one, 1), (&two, 2)] {
        session
            .relay
            .registered(
                Reclaim {
                    code: 123456,
                    secret: [byte; 16],
                },
                true,
            )
            .await;
    }
    let both = events(&host);
    assert_eq!(both[0]["server"], "home:1");
    assert_eq!(both[1]["token"], "work");
    assert_ne!(both[0]["secret"], both[1]["secret"]);
    let (v, _v) = mpsc::channel(video::QUEUE);
    let (a, _a) = mpsc::channel(audio::QUEUE);
    let (out, _c, _b) = queue::channel();
    let subscribe = |s: &Session| {
        s.while_active(|sh| {
            sh.video.set_settings(s.id, &v, Default::default());
            sh.audio.subscribe(s.id, a.clone(), out.clone());
        })
    };
    assert!(subscribe(&one) && subscribe(&two));
    assert_eq!(
        events(&host),
        [
            json!({"type":"video","active":true}),
            json!({"type":"audio","active":true})
        ]
    );
    work.offline();
    assert!(!subscribe(&two));
    assert!(!two.event(json!({"type":"input"})));
    assert!(
        events(&host)
            .iter()
            .all(|e| e["type"] == "controllers" && e["server"] == "work:2")
    );
    drop(one);
    assert_eq!(
        events(&host),
        [
            json!({"type":"video","active":false}),
            json!({"type":"audio","active":false})
        ]
    );
}

#[test]
fn ios_cannot_be_switched_to_control_mode() {
    let mut cfg = config(json!([]));
    cfg.platform = Platform::Ios;
    cfg.input = true;
    let (host, _) = Host::capture(cfg);
    let relay = fake(&host, "home:1", "one");
    host.call(r#"{"op":"viewOnly","on":false}"#).unwrap();
    host.call(r#"{"op":"permissions","input":true}"#).unwrap();
    assert!(*relay.view_only().borrow());
    let info = host.shared.info.lock().unwrap();
    assert!(!info.input && !info.touch && info.actions.is_empty());
}
