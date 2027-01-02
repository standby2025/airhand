//! Each relay and the LAN listener own their transport, identity, pairing
//! attempts and sessions. Only relays have certificate trust and control codes.
//! The capture pipeline never uses a broker-provided session ID as a key:
//! two independent brokers may legitimately choose the same one.
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use airhand_link::host::{
    Admission, Admitted, Encoded, Gate, HostCmd, HostEvents, Pairing, PairingState, PairingStore,
};
use airhand_link::net::{
    MemoryTrust, TrustStore, format_fingerprint, parse_fingerprint, relay_address,
};
use airhand_link::secure::{Identity, PairingAttempt};
use airhand_link::tasks::OwnedTask;
use airhand_link::{LinkConfig, ServerState, lan};
use airhand_proto::handshake::{PublicKey, SessionMode};
use airhand_proto::signal::Reclaim;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc, watch};

use super::{Shared, session};
use crate::ctl::Learned;
use crate::queue::Queue;
use crate::rt::rt;
use crate::{hex, unhex};

const MAX_RELAYS: usize = 16;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RelayConfig {
    pub server: String,
    pub token: String,
    /// Required only for the reserved `lan` registration.
    pub lan_port: Option<u16>,
    #[serde(default)]
    pub fingerprint: String,
    pub trust: Option<Learned>,
    pub identity: Option<String>,
    pub reclaim: Option<SavedCode>,
    pub pairing: Option<PairingState>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct SavedCode {
    pub code: u32,
    pub secret: String,
}

/// A live activation cannot silently move to a new listener or relay pin.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Lan(u16),
    Relay(Option<[u8; 32]>),
}

pub(super) struct Prepared {
    pub link: LinkConfig,
    token: String,
    target: Target,
    trust: Option<[u8; 32]>,
    key: Option<[u8; 32]>,
    reclaim: Option<Reclaim>,
    pairing: Option<PairingState>,
}

fn exact_hex<const N: usize>(value: &str) -> Result<[u8; N]> {
    ensure!(
        value.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid host credential"
    );
    unhex(value).context("invalid host credential length")
}

/// No task may start or publish a newly generated key until the entire
/// desired set is valid. Never overwrite a running gate with a UI snapshot.
pub(super) fn prepare(
    current: &HashMap<String, Registration>,
    configs: &[RelayConfig],
    name: &str,
    os: &str,
) -> Result<Vec<Prepared>> {
    let mut addresses = HashSet::new();
    let mut has_lan = false;
    let mut tokens = HashSet::new();
    let mut identities = HashSet::new();
    let mut additions = Vec::new();
    for cfg in configs {
        let target = if cfg.server == lan::NAMESPACE {
            ensure!(!has_lan, "duplicate LAN listener");
            has_lan = true;
            ensure!(
                cfg.fingerprint.is_empty() && cfg.trust.is_none() && cfg.reclaim.is_none(),
                "LAN sharing cannot use relay credentials"
            );
            let port = cfg.lan_port.context("missing LAN port")?;
            ensure!(port != 0, "invalid LAN port");
            Target::Lan(port)
        } else {
            ensure!(cfg.lan_port.is_none(), "lanPort is only valid for LAN");
            ensure!(
                addresses.insert(relay_address(&cfg.server)?),
                "duplicate host relay"
            );
            ensure!(addresses.len() <= MAX_RELAYS, "too many shared relays");
            let pin = parse_fingerprint(&cfg.fingerprint)?;
            ensure!(
                cfg.fingerprint.is_empty() || pin.is_some(),
                "invalid host pin"
            );
            Target::Relay(pin)
        };
        ensure!(
            !cfg.token.is_empty() && cfg.token.len() <= 128 && tokens.insert(&cfg.token),
            "invalid or duplicate host activation"
        );
        if let Some(active) = current.values().find(|r| r.matches(&cfg.token)) {
            ensure!(
                active.relay.events.server == cfg.server && active.target == target,
                "cannot retarget a live host activation"
            );
            ensure!(
                identities.insert(*active.relay.identity.public()),
                "duplicate host identity"
            );
            continue;
        }
        let trust = if let Some(t) = &cfg.trust {
            ensure!(t.server == cfg.server, "trust belongs to another relay");
            Some(parse_fingerprint(&t.fp)?.context("empty saved host trust")?)
        } else {
            None
        };
        let key = cfg.identity.as_deref().map(exact_hex::<32>).transpose()?;
        if let Some(k) = key {
            ensure!(
                k != [0; 32] && identities.insert(*Identity::from_private(k).public()),
                "invalid or duplicate host identity"
            );
        }
        let reclaim = if let Some(saved) = &cfg.reclaim {
            ensure!(
                (airhand_proto::CODE_MIN..=airhand_proto::CODE_MAX).contains(&saved.code),
                "invalid saved control code"
            );
            ensure!(
                matches!(target, Target::Relay(Some(_))) || trust.is_some(),
                "saved host code requires relay trust"
            );
            Some(Reclaim {
                code: saved.code,
                secret: exact_hex(&saved.secret)?,
            })
        } else {
            None
        };
        if let Some(pairing) = &cfg.pairing {
            ensure!(
                airhand_proto::parse_pairing(&pairing.code).is_some()
                    && pairing.paired.len() <= airhand_link::host::pairing::MAX_PAIRED
                    && pairing
                        .paired
                        .iter()
                        .all(|p| exact_hex::<32>(&p.key).is_ok()),
                "invalid host pairing state"
            );
        }
        additions.push(Prepared {
            link: match target {
                Target::Lan(port) => LinkConfig::lan(port, name, os),
                Target::Relay(_) => LinkConfig::new(&cfg.server, &cfg.fingerprint, name, os)?,
            },
            token: cfg.token.clone(),
            target,
            trust,
            key,
            reclaim,
            pairing: cfg.pairing.clone(),
        });
    }
    Ok(additions)
}

struct Events {
    server: String,
    token: String,
    active: AtomicBool,
    queue: Arc<Queue<String>>,
}

impl Events {
    fn push(&self, mut event: Value) -> bool {
        if !self.active.load(Ordering::Acquire) {
            return false;
        }
        event["server"] = json!(self.server);
        event["token"] = json!(self.token);
        self.queue.push(event.to_string())
    }
}

struct PairingEvents(Arc<Events>);

impl PairingStore for PairingEvents {
    fn changed(&self, state: &PairingState) {
        self.0.push(json!({ "type": "pairing", "state": state }));
    }
}

struct HostTrust {
    memory: MemoryTrust,
    events: Arc<Events>,
}

impl TrustStore for HostTrust {
    fn load(&self, server: &str) -> Option<[u8; 32]> {
        self.memory.load(server)
    }

    fn save(&self, server: &str, fp: [u8; 32]) {
        self.memory.save(server, fp);
        self.events
            .push(json!({ "type": "serverTrust", "fp": format_fingerprint(&fp) }));
    }
}

pub(super) struct Registration {
    pub relay: Arc<Relay>,
    target: Target,
    commands: mpsc::UnboundedSender<HostCmd>,
    task: Option<OwnedTask<()>>,
}

impl Registration {
    pub fn start(shared: Arc<Shared>, prepared: Prepared) -> Self {
        let relay = Relay::new(shared, &prepared);
        let keep = !prepared.link.is_lan();
        let link = if keep {
            prepared.link.with_store(Arc::new(HostTrust {
                memory: MemoryTrust::with(&relay.events.server, prepared.trust),
                events: relay.events.clone(),
            }))
        } else {
            prepared.link
        };
        let (commands, rx) = mpsc::unbounded_channel();
        let gate = relay.clone();
        let task = rt().spawn(airhand_link::host::run(
            Arc::new(link),
            keep,
            prepared.reclaim,
            relay.clone(),
            move |inc| {
                let local = gate.session();
                async move {
                    if let Some(local) = local {
                        let _ = session::run(inc, local).await;
                    }
                }
            },
            rx,
        ));
        Self {
            relay,
            target: prepared.target,
            commands,
            task: Some(OwnedTask(task)),
        }
    }

    pub fn matches(&self, token: &str) -> bool {
        self.relay.events.token == token
    }

    pub fn send(&self, command: HostCmd) {
        let _ = self.commands.send(command);
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.relay.events.active.store(false, Ordering::Release);
        // Revoke subscriptions synchronously before returning to the platform.
        // Sending Bye is best effort and must never block the app's UI thread.
        let connected = self.relay.disconnect();
        if connected && let Some(mut task) = self.task.take() {
            self.send(HostCmd::Stop);
            rt().spawn(async move {
                let _ = tokio::time::timeout(Duration::from_secs(1), &mut task.0).await;
            });
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ControllerView {
    id: String,
    key: String,
    name: String,
    ip: String,
    safety: String,
    just_paired: bool,
    view_only: bool,
}

#[derive(Default)]
struct Client {
    viewer: Option<ControllerView>,
    files: Option<airhand_link::files::Files>,
}

#[derive(Default)]
struct Clients {
    connected: bool,
    entries: std::collections::BTreeMap<u64, Client>,
}

pub(super) struct Relay {
    pub shared: Arc<Shared>,
    events: Arc<Events>,
    identity: Identity,
    pub pairing: Pairing,
    clients: Mutex<Clients>,
    pub broadcast: broadcast::Sender<Encoded>,
}

impl Relay {
    pub(super) fn new(shared: Arc<Shared>, prepared: &Prepared) -> Arc<Self> {
        let events = Arc::new(Events {
            server: prepared.link.server.clone(),
            token: prepared.token.clone(),
            active: AtomicBool::new(true),
            queue: shared.events.clone(),
        });
        let identity = prepared.key.map(Identity::from_private).unwrap_or_else(|| {
            let id = Identity::generate();
            events.push(json!({ "type": "identity", "key": hex(id.private()) }));
            id
        });
        let pairing = Pairing::new(prepared.pairing.clone(), PairingEvents(events.clone()));
        if prepared.pairing.is_some() {
            PairingEvents(events.clone()).changed(&pairing.state());
        }
        Arc::new(Self {
            shared,
            events,
            identity,
            pairing,
            clients: Mutex::default(),
            broadcast: broadcast::channel(32).0,
        })
    }

    pub fn session(self: &Arc<Self>) -> Option<Arc<Session>> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut clients = self.clients.lock().unwrap();
        if !clients.connected || !self.events.active.load(Ordering::Acquire) {
            return None;
        }
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        clients.entries.insert(id, Client::default());
        Some(Arc::new(Session {
            id,
            relay: self.clone(),
        }))
    }

    fn report(&self, clients: &Clients) {
        let list: Vec<_> = clients
            .entries
            .values()
            .filter_map(|c| c.viewer.as_ref())
            .collect();
        self.events
            .push(json!({ "type": "controllers", "list": list }));
    }

    fn remove_media(&self, id: u64) {
        self.shared.video.remove(id);
        self.shared.audio.unsubscribe(id);
    }

    fn disconnect(&self) -> bool {
        let mut clients = self.clients.lock().unwrap();
        let connected = std::mem::take(&mut clients.connected);
        for id in clients.entries.keys() {
            self.remove_media(*id);
        }
        clients.entries.clear();
        if connected {
            self.report(&clients);
        }
        connected
    }

    pub fn controlling(&self) -> bool {
        self.clients
            .lock()
            .unwrap()
            .entries
            .values()
            .any(|c| c.viewer.as_ref().is_some_and(|v| !v.view_only))
    }

    pub fn offer(&self, provider: Arc<crate::files::FdFiles>) {
        for client in self.clients.lock().unwrap().entries.values() {
            if client.viewer.as_ref().is_some_and(|v| !v.view_only)
                && let Some(files) = &client.files
            {
                files.offer(provider.clone());
            }
        }
    }
}

impl Gate for Relay {
    fn view_only(&self) -> watch::Receiver<bool> {
        self.shared.view_only.subscribe()
    }

    fn identity(&self) -> Identity {
        self.identity.clone()
    }

    fn begin_pairing(&self) -> Option<Box<dyn PairingAttempt + '_>> {
        if !self.events.active.load(Ordering::Acquire) {
            return None;
        }
        self.pairing.begin()
    }

    fn is_known(&self, key: &PublicKey) -> bool {
        self.events.active.load(Ordering::Acquire) && self.pairing.is_known(key)
    }
}

impl HostEvents for Relay {
    fn lan_addresses(&self, addresses: Vec<std::net::SocketAddr>) {
        self.events
            .push(json!({ "type": "lanAddresses", "addresses": addresses }));
    }

    fn server(&self, state: ServerState) {
        self.clients.lock().unwrap().connected = state == ServerState::Connected;
        self.events
            .push(json!({ "type": "server", "state": state }));
    }

    async fn registered(&self, code: Reclaim, _changed: bool) {
        self.events
            .push(json!({ "type": "registered", "code": code.code, "secret": hex(&code.secret) }));
    }

    async fn released(&self) {
        self.events.push(json!({ "type": "released" }));
    }

    fn ended(&self, _wire_id: u64) {
        // Session::drop handles both normal completion and cancellation.
    }

    fn offline(&self) {
        self.disconnect();
    }

    fn kicked(&self, cmd: HostCmd) {
        if cmd == HostCmd::NewCode {
            self.pairing.reset();
        }
    }
}

pub(super) struct Session {
    pub id: u64,
    pub relay: Arc<Relay>,
}

impl Session {
    // The same lock guards teardown and subscribing, so an old request can
    // never restart capture after its relay has been removed.
    pub fn while_active(&self, run: impl FnOnce(&Shared)) -> bool {
        let clients = self.relay.clients.lock().unwrap();
        if !clients.entries.contains_key(&self.id) {
            return false;
        }
        run(&self.relay.shared);
        true
    }

    pub fn event(&self, mut event: Value) -> bool {
        // The injector must not let a stale ReleaseAll cancel another
        // controller's gesture, even when both use the same relay.
        event["session"] = json!(self.id.to_string());
        let clients = self.relay.clients.lock().unwrap();
        clients.entries.contains_key(&self.id) && self.relay.events.push(event)
    }

    pub fn admitted(
        &self,
        ip: std::net::IpAddr,
        a: &Admitted,
        files: Option<airhand_link::files::Files>,
    ) {
        let mut clients = self.relay.clients.lock().unwrap();
        if let Some(client) = clients.entries.get_mut(&self.id) {
            client.files = files;
            client.viewer = Some(ControllerView {
                id: self.id.to_string(),
                key: hex(&a.key),
                name: a.name.clone(),
                ip: ip.to_string(),
                safety: a.safety.clone(),
                just_paired: a.admission == Admission::Paired,
                view_only: a.mode == SessionMode::ViewOnly,
            });
            self.relay.report(&clients);
        }
    }

    pub fn set_view_only(&self, on: bool) {
        let mut clients = self.relay.clients.lock().unwrap();
        if let Some(v) = clients
            .entries
            .get_mut(&self.id)
            .and_then(|c| c.viewer.as_mut())
        {
            v.view_only = on;
            self.relay.report(&clients);
        }
    }

    /// Stop media before the transport waits for the peer's final FIN.
    /// Also called by Drop if a handshake is cancelled before Phone exists.
    pub fn finish(&self) {
        let mut clients = self.relay.clients.lock().unwrap();
        if let Some(entry) = clients.entries.remove(&self.id) {
            self.relay.remove_media(self.id);
            if entry.viewer.is_some() {
                self.relay.report(&clients);
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.finish();
    }
}
