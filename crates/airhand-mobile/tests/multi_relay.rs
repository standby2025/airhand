//! `cargo test --locked -p airhand-mobile --test multi_relay -- --ignored`.
//! The broker test requires `cargo build -p airhand-server` first. For the
//! LAN-only case use `--ignored --exact e2e_mobile_lan_pair_and_reconnect`.
//! Two loopback brokers or a brokerless LAN listener on this machine.
//! No native capture, input injection or clipboard.

use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use airhand_link::secure::Identity;
use airhand_mobile::{ctl::Ctl, hex, host::Host, unhex};
use airhand_proto::session::QualitySettings;
use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(20);

fn token(activation: u8) -> Value {
    json!(format!(
        "{:08x}-0000-4000-8000-{activation:012}",
        std::process::id()
    ))
}

struct TestRelay {
    server: String,
    dir: PathBuf,
    child: Option<Child>,
}

impl TestRelay {
    fn spawn(socket: UdpSocket) -> Self {
        let addr = socket.local_addr().unwrap();
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "airhand-mobile-{}-{stamp}-{}",
            std::process::id(),
            addr.port()
        ));
        std::fs::create_dir(&dir).unwrap();
        let mut relay = Self {
            server: addr.to_string(),
            dir,
            child: None,
        };
        let exe = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "../../target/debug/airhand-server{}",
            std::env::consts::EXE_SUFFIX
        ));
        let mut command = Command::new(exe);
        command.env_clear();
        // Winsock needs SystemRoot to load its providers.
        #[cfg(windows)]
        command.env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
        drop(socket);
        relay.child = Some(
            command
                .current_dir(&relay.dir)
                .env("AIRHAND_LISTEN", &relay.server)
                .env("AIRHAND_CERT", relay.dir.join("cert.pem"))
                .env("AIRHAND_KEY", relay.dir.join("key.pem"))
                .env("AIRHAND_DB", relay.dir.join("relay.db"))
                .env("RUST_LOG", "warn")
                .spawn()
                .expect("build airhand-server first"),
        );
        relay
    }

    fn config(&self, activation: u8) -> Value {
        json!({
            "server": self.server, "token": token(activation),
            "fingerprint": "", "trust": null, "identity": null, "reclaim": null, "pairing": null
        })
    }
}

impl Drop for TestRelay {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

// The mobile bridge returns strings for service events and bytes for
// sessions. These view-only probes never receive actual media packets.
fn poll<T: AsRef<[u8]>>(receive: impl Fn(Duration) -> Option<T>) -> impl Iterator<Item = Value> {
    let deadline = Instant::now() + TIMEOUT;
    std::iter::from_fn(move || {
        let raw = receive(deadline.checked_duration_since(Instant::now())?)?;
        Some(serde_json::from_slice(raw.as_ref()).unwrap())
    })
}

// Registrations and handshakes can interleave. Keep events for the other
// activation, including unexpected changes to the retained registration.
struct Inbox<'a> {
    host: &'a Host,
    pending: Vec<Value>,
}

impl Inbox<'_> {
    #[track_caller]
    fn next(&mut self, relay: &Value, kind: &str) -> Value {
        let matches = |e: &Value| {
            e["type"] == kind && e["server"] == relay["server"] && e["token"] == relay["token"]
        };
        if let Some(i) = self.pending.iter().position(matches) {
            return self.pending.remove(i);
        }
        for e in poll(|left| self.host.poll_event(left)) {
            if matches(&e) {
                return e;
            }
            self.pending.push(e);
        }
        panic!("timed out waiting for {kind} on {}", relay["server"]);
    }

    fn registration(&mut self, relay: &Value) -> Value {
        let event = self.next(relay, "registered");
        while self.next(relay, "server")["state"]["state"] != "connected" {}
        assert!(unhex::<16>(event["secret"].as_str().unwrap()).is_some());
        json!({"code": event["code"], "secret": event["secret"]})
    }

    fn lan_address(&mut self, row: &Value) -> Value {
        let server = self.next(row, "server");
        assert_eq!(server["state"]["state"], "connected", "{server}");
        let event = self.next(row, "lanAddresses");
        let addresses = event["addresses"].as_array().unwrap();
        for address in addresses {
            let socket = airhand_link::lan::parse_address(address.as_str().unwrap()).unwrap();
            assert_eq!(socket.to_string(), *address);
            assert_eq!(row["lanPort"], socket.port());
        }
        addresses.first().expect("bound LAN address").clone()
    }

    fn save(&mut self, relay: &mut Value) {
        relay["identity"] = self.next(relay, "identity")["key"].take();
        let trust = self.next(relay, "serverTrust");
        relay["trust"] = json!({"server": trust["server"], "fp": trust["fp"]});
        relay["reclaim"] = self.registration(relay);
        relay["pairing"] = self.next(relay, "pairing")["state"].take();
        assert_eq!(relay["pairing"]["paired"], json!([]));
    }

    fn admitted(&mut self, relay: &mut Value, me: &Identity, paired: bool) -> u64 {
        if paired {
            relay["pairing"] = self.next(relay, "pairing")["state"].take();
        }
        let key = hex(me.public());
        assert_eq!(relay["pairing"]["paired"][0]["key"], key);
        let event = self.next(relay, "controllers");
        let list = event["list"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["key"], key);
        assert_eq!(list[0]["justPaired"], paired);
        assert_eq!(list[0]["viewOnly"], true);
        list[0]["id"].as_str().unwrap().parse().unwrap()
    }

    fn video(&mut self, active: bool) {
        assert_eq!(
            self.next(&Value::Null, "video"),
            json!({"type":"video", "active":active})
        );
    }
}

struct Probe {
    ctl: Arc<Ctl>,
    host_key: String,
    settings: QualitySettings,
}

impl Probe {
    fn new(relay: &Value, me: &Identity, fps: u8) -> Self {
        let fingerprint = if relay["server"] == "lan" {
            ""
        } else {
            relay["trust"]["fp"].as_str().unwrap()
        };
        let cfg = serde_json::from_value(json!({
            "server": relay["server"], "fingerprint": fingerprint,
            "name": "probe", "os": "test", "identity": hex(me.private())
        }))
        .unwrap();
        let ctl = Ctl::start(&cfg).unwrap();
        poll(|left| ctl.poll_event(left))
            .find(|e| e["type"] == "server" && e["state"]["state"] == "connected")
            .expect("controller connection");
        let id = Identity::from_private(unhex(relay["identity"].as_str().unwrap()).unwrap());
        Self {
            ctl,
            host_key: hex(id.public()),
            settings: QualitySettings {
                fps,
                ..Default::default()
            },
        }
    }

    fn connect(&self, relay: &Value, pair: bool) -> Result<u32, String> {
        let cmd = json!({
            "cmd": "connect", "code": relay["reclaim"]["code"].to_string(),
            "mode": {"kind":"viewOnly"}, "route": "relayOnly", "hostKey": self.host_key,
            "settings": self.settings, "pairing": pair.then_some(&relay["pairing"]["code"])
        });
        let result: Value = serde_json::from_str(&self.ctl.call(&cmd.to_string())).unwrap();
        if let Some(err) = result.get("err") {
            return Err(err["kind"].as_str().unwrap().to_owned());
        }
        assert_eq!(result["ok"]["hostKey"], self.host_key);
        serde_json::from_value(result["ok"]["sid"].clone()).map_err(|e| e.to_string())
    }

    fn closed(&self, sid: u32, reason: &str) {
        let e = poll(|left| self.ctl.poll_session(sid, left))
            .find(|e| e["type"] == "closed")
            .expect("session close");
        assert_eq!(e["reason"]["kind"], reason, "session {sid}: {e}");
    }

    fn pause(&self, sid: u32, paused: bool) {
        let settings = QualitySettings {
            video_paused: paused,
            ..self.settings
        };
        let cmd = json!({"cmd":"settings", "sid":sid, "settings":settings});
        let result: Value = serde_json::from_str(&self.ctl.call(&cmd.to_string())).unwrap();
        assert_eq!(result, json!({"ok":null}));
    }
}

#[test]
#[ignore = "binds this machine's private network interfaces; no relay required"]
fn e2e_mobile_lan_pair_and_reconnect() -> anyhow::Result<()> {
    let [first, second] = [(); 2].map(|_| UdpSocket::bind("0.0.0.0:0").unwrap());
    let mut row = json!({"server":"lan","lanPort":first.local_addr()?.port(),"token":token(1)});
    drop(first);
    let host = Host::start(serde_json::from_value(json!({
        "relays":[row], "name":"phone", "os":"test", "version":env!("CARGO_PKG_VERSION"),
        "displays":[{"index":0,"name":"test","x":0,"y":0,"width":640,"height":480,"primary":true}],
        "codecs":["h264"], "platform":"android", "input":true, "actions":["lockScreen"]
    }))?)?;
    let mut events = Inbox {
        host: &host,
        pending: Vec::new(),
    };
    row["identity"] = events.next(&row, "identity")["key"].take();
    row["pairing"] = events.next(&row, "pairing")["state"].take();
    let address = events.lan_address(&row);
    let me = Identity::generate();
    let probe = Probe::new(&row, &me, 30);
    let call =
        |cmd: &Value| -> Value { serde_json::from_str(&probe.ctl.call(&cmd.to_string())).unwrap() };
    let mut connect = json!({
        "cmd":"connect","code":address,"mode":{"kind":"viewOnly"},"resume":null
    });
    assert_eq!(call(&connect)["err"]["kind"], "pairingRequired");
    connect["pairing"] = row["pairing"]["code"].clone();
    let result = call(&connect);
    let info = &result["ok"];
    assert_eq!(info["code"], address, "{result}");
    assert_eq!(info.get("resume"), Some(&Value::Null));
    assert_eq!(info["hostKey"], probe.host_key);
    assert_eq!(info["hostName"], "phone");
    let sid = serde_json::from_value(info["sid"].clone())?;
    events.admitted(&mut row, &me, true);
    events.video(true);

    // A new activation on a different port restores the same LAN identity
    // and paired controllers. No broker trust, reclaim or resume is involved.
    row["token"] = token(2);
    row["lanPort"] = json!(second.local_addr()?.port());
    drop(second);
    host.call(&json!({"op":"setRelays","relays":[row]}).to_string())?;
    probe.closed(sid, "kicked");
    events.video(false);
    assert_eq!(events.next(&row, "pairing")["state"], row["pairing"]);
    let address = events.lan_address(&row);
    connect["code"] = address.clone();
    connect["pairing"] = Value::Null;
    connect["hostKey"] = json!(hex(Identity::generate().public()));
    assert_eq!(call(&connect)["err"]["kind"], "hostKeyChanged");
    connect["hostKey"] = info["hostKey"].clone();
    let result = call(&connect);
    assert_eq!(result["ok"]["code"], address, "{result}");
    assert_eq!(result["ok"].get("resume"), Some(&Value::Null));
    let sid = serde_json::from_value(result["ok"]["sid"].clone())?;
    events.admitted(&mut row, &me, false);
    events.video(true);
    assert_eq!(
        call(&json!({"cmd":"deviceAction","action":"lockScreen",
            "hostKey":probe.host_key,"code":address,"resume":null})),
        json!({"ok":"accepted"})
    );
    assert_eq!(
        events.next(&row, "input")["events"],
        json!([{"type":"system","action":"lockScreen"}])
    );
    host.call(&json!({"op":"kickAll","server":"lan","token":row["token"]}).to_string())?;
    probe.closed(sid, "kicked");
    events.video(false);
    host.call(&json!({"op":"forgetPaired","server":"lan","token":row["token"]}).to_string())?;
    assert_eq!(events.next(&row, "pairing")["state"]["paired"], json!([]));
    assert_eq!(call(&connect)["err"]["kind"], "pairingRequired");
    host.stop();
    for event in &events.pending {
        assert!(!matches!(
            event["type"].as_str(),
            Some("registered" | "released" | "serverTrust")
        ));
    }
    Ok(())
}

#[test]
#[ignore = "build airhand-server first"]
fn e2e_two_relays_remain_independent() -> anyhow::Result<()> {
    // Reserve both ports before handing either one to a child.
    let sockets = [(); 2].map(|_| UdpSocket::bind("127.0.0.1:0").unwrap());
    let [home_server, work_server] = sockets.map(TestRelay::spawn);
    let mut home = home_server.config(1);
    let mut work = work_server.config(2);
    let host = Host::start(serde_json::from_value(json!({
        "relays": [home, work], "name": "phone", "os": "test", "version": env!("CARGO_PKG_VERSION"),
        "displays": [{"index":0, "name":"test", "x":0, "y":0, "width":640, "height":480, "primary":true}],
        "codecs": ["h264"], "input": false, "viewOnly": true, "touch": false, "actions": [],
        "platform": "android"
    }))?)?;
    let mut events = Inbox {
        host: &host,
        pending: Vec::new(),
    };
    events.save(&mut home);
    events.save(&mut work);
    // Numeric control codes may coincide across independent servers.
    assert_ne!(home["reclaim"]["secret"], work["reclaim"]["secret"]);
    assert_ne!(home["trust"]["fp"], work["trust"]["fp"]);
    let me = Identity::generate();
    let a = Probe::new(&home, &me, 30);
    let b = Probe::new(&work, &me, 60);
    assert_ne!(a.host_key, b.host_key);

    let first = a.connect(&home, true).unwrap();
    let first_id = events.admitted(&mut home, &me, true);
    events.video(true);
    assert_eq!(b.connect(&work, false).unwrap_err(), "pairingRequired");
    let second = b.connect(&work, true).unwrap();
    assert_ne!(events.admitted(&mut work, &me, true), first_id);
    assert_eq!(host.video_hub().tick().unwrap().fps, 60);

    host.call(&json!({"op":"setRelays", "relays":[home]}).to_string())?;
    b.closed(second, "kicked");
    assert_eq!(host.video_hub().tick().unwrap().fps, 30);
    // Only the original home SID can now stop and restart the shared demand.
    a.pause(first, true);
    events.video(false);
    a.pause(first, false);
    events.video(true);

    let scoped = |op: &str, relay: &Value| {
        json!({"op":op, "server":relay["server"], "token":relay["token"]}).to_string()
    };
    let stale = scoped("forgetPaired", &work);
    work["token"] = token(3);
    host.call(&json!({"op":"setRelays", "relays":[home, work]}).to_string())?;
    assert_eq!(events.registration(&work), work["reclaim"]);
    assert_eq!(events.next(&work, "pairing")["state"], work["pairing"]);
    assert!(host.call(&stale).is_err());
    let resumed = b.connect(&work, false).unwrap();
    assert_ne!(events.admitted(&mut work, &me, false), first_id);

    host.call(&scoped("newPairingCode", &work))?;
    let pairing = events.next(&work, "pairing");
    assert_eq!(pairing["state"]["paired"], work["pairing"]["paired"]);
    host.call(&scoped("newCode", &work))?;
    b.closed(resumed, "codeChanged");
    events.next(&work, "released");
    assert_eq!(events.next(&work, "pairing")["state"]["paired"], json!([]));
    let rotated = events.registration(&work);
    assert_ne!(rotated["code"], work["reclaim"]["code"]);
    work["reclaim"] = rotated;
    assert_eq!(b.connect(&work, false).unwrap_err(), "pairingRequired");

    // The same live session still drives video. A fresh handshake on the
    // original control code must also succeed without pairing again.
    a.pause(first, true);
    events.video(false);
    for e in &events.pending {
        assert_ne!(e["type"], "video", "unexpected capture transition");
        assert_ne!(e["server"], home["server"], "home changed: {}", e["type"]);
    }
    let extra = a.connect(&home, false).unwrap();
    let controllers = events.next(&home, "controllers");
    let list = controllers["list"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    let original = first_id.to_string();
    assert!(list.iter().any(|c| c["id"] == original));
    host.stop();
    a.closed(first, "kicked");
    a.closed(extra, "kicked");
    Ok(())
}
