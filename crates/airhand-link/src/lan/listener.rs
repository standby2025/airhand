use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use airhand_proto::handshake::MAX_MSG;
use airhand_proto::session::ByeReason;
use airhand_proto::signal::Peer;
use anyhow::{Result, ensure};
use quinn::{Connection, Endpoint, ServerConfig};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout};
use tracing::debug;

use super::{Binding, CONNECT_TIMEOUT, endpoint, private, tls, transport};
use crate::host::{HostCmd, HostEvents, Incoming, Origin};
use crate::tasks::OwnedTask;
use crate::{LinkConfig, Problem, ServerState};

const MAX_SESSIONS: usize = 32;
const MAX_ADDRESSES: usize = 16;
const REFRESH: Duration = Duration::from_secs(5);
const WINDOW: Duration = Duration::from_secs(30);

/// Bound both the source table and the work one IP (IPv6 /64) can start.
/// This is in addition to the shared, persistent pairing-attempt budget.
#[derive(Default)]
struct Limits(HashMap<IpAddr, (Instant, u32)>);

impl Limits {
    fn admit(&mut self, ip: IpAddr, now: Instant) -> bool {
        let key = match ip {
            IpAddr::V4(_) => ip,
            IpAddr::V6(ip) => IpAddr::V6((u128::from(ip) & (u128::MAX << 64)).into()),
        };
        if self.0.len() >= 512 && !self.0.contains_key(&key) {
            self.0
                .retain(|_, (start, _)| now.duration_since(*start) < WINDOW);
            if self.0.len() >= 512 {
                return false;
            }
        }
        let slot = self.0.entry(key).or_insert((now, 0));
        if now.duration_since(slot.0) >= WINDOW {
            *slot = (now, 0);
        }
        if slot.1 >= 24 {
            return false;
        }
        slot.1 += 1;
        true
    }
}

fn interfaces(port: u16) -> Result<BTreeSet<SocketAddr>> {
    ensure!(port != 0, "LAN listen port cannot be zero");
    let mut addresses = BTreeSet::new();
    for iface in if_addrs::get_if_addrs()? {
        let ip = iface.ip();
        if !iface.is_oper_up() || iface.is_p2p() || !private(ip) {
            continue;
        }
        // Cellular interfaces can also have private carrier-assigned IPs.
        if ["rmnet", "v4-rmnet", "pdp_ip", "ccmni", "wwan"]
            .iter()
            .any(|prefix| iface.name.starts_with(prefix))
        {
            continue;
        }
        addresses.insert(SocketAddr::new(ip, port));
    }
    Ok(addresses.into_iter().take(MAX_ADDRESSES).collect())
}

struct Listener {
    endpoint: Endpoint,
    accept: OwnedTask<()>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.endpoint.close(0u32.into(), b"LAN listener stopped");
    }
}

impl Listener {
    fn bind(
        address: SocketAddr,
        config: &ServerConfig,
        tx: mpsc::Sender<quinn::Incoming>,
    ) -> Result<Self> {
        let endpoint = endpoint(address, Some(config.clone()))?;
        let source = endpoint.clone();
        let accept = OwnedTask(tokio::spawn(async move {
            while let Some(incoming) = source.accept().await {
                // Ignore before TLS. Never accept traffic from a public source.
                if !private(incoming.remote_address().ip()) {
                    incoming.ignore();
                } else if let Err(err) = tx.try_send(incoming) {
                    err.into_inner().ignore();
                }
            }
        }));
        Ok(Self { endpoint, accept })
    }
}

pub(super) async fn begin(incoming: quinn::Incoming) -> Result<(Connection, Binding, Vec<u8>)> {
    let conn = incoming.await?;
    let binding = Binding::new(&conn)?;
    let mut first = conn.accept_uni().await?;
    let init = first.read_to_end(MAX_MSG).await?;
    ensure!(!init.is_empty(), "missing LAN handshake");
    Ok((conn, binding, init))
}

pub(crate) async fn listen<E, S, F>(
    config: Arc<LinkConfig>,
    port: u16,
    events: Arc<E>,
    session: S,
    mut commands: mpsc::UnboundedReceiver<HostCmd>,
) where
    E: HostEvents,
    S: Fn(Incoming) -> F + Send + Sync + 'static,
    F: Future<Output = ()> + Send + 'static,
{
    let tls = match tls::Cert::generate().and_then(|c| c.lan_listener(transport())) {
        Ok(tls) => tls,
        Err(e) => {
            events.server(ServerState::Disconnected {
                reason: Problem::failed(e),
            });
            return;
        }
    };
    let mut listeners = BTreeMap::<SocketAddr, Listener>::new();
    let mut status = None;
    let mut limits = Limits::default();
    let mut sessions = JoinSet::new();
    let session = Arc::new(session);
    let (tx, mut incoming) = mpsc::channel::<quinn::Incoming>(MAX_SESSIONS);
    let (kick, _) = watch::channel(ByeReason::Kicked);
    let mut tick = tokio::time::interval(REFRESH);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            cmd = commands.recv() => {
                let cmd = cmd.unwrap_or(HostCmd::Stop);
                kick.send_replace(cmd.reason());
                events.kicked(cmd);
                if cmd == HostCmd::Stop {
                    // Stop accepting first; let existing sessions deliver Bye.
                    for listener in listeners.values() {
                        listener.accept.abort();
                    }
                    let _ = timeout(Duration::from_millis(800), async {
                        while let Some(done) = sessions.join_next().await {
                            if let Ok(Some(id)) = done { events.ended(id); }
                        }
                    }).await;
                    break;
                }
            }
            Some(done) = sessions.join_next() => {
                if let Ok(Some(id)) = done { events.ended(id); }
            }
            _ = tick.tick() => {
                // Bind concrete private addresses, never wildcard listeners.
                // Keep unchanged sockets (including active sessions) on DHCP changes.
                let scan = tokio::task::spawn_blocking(move || interfaces(port)).await;
                let mut failure = None;
                match scan.unwrap_or_else(|e| Err(e.into())) {
                    Ok(addresses) => {
                        listeners.retain(|a, l| addresses.contains(a) && !l.accept.is_finished());
                        for addr in addresses {
                            if let std::collections::btree_map::Entry::Vacant(entry) = listeners.entry(addr) {
                                match Listener::bind(addr, &tls, tx.clone()) {
                                    Ok(l) => { entry.insert(l); }
                                    Err(e) => { failure = Some(e); }
                                }
                            }
                        }
                    }
                    Err(e) => failure = Some(e),
                }
                let addresses: Vec<_> = listeners.keys().copied().collect();
                let state = if addresses.is_empty() {
                    ServerState::Disconnected {
                        reason: Problem::failed(failure.unwrap_or_else(|| anyhow::anyhow!("no active private network interface"))),
                    }
                } else {
                    ServerState::Connected
                };
                let next = (addresses, state);
                if status.as_ref() != Some(&next) {
                    events.server(next.1.clone());
                    events.lan_addresses(next.0.clone());
                    status = Some(next);
                }
            }
            Some(request) = incoming.recv() => {
                let ip = request.remote_address().ip();
                if sessions.len() >= MAX_SESSIONS || !limits.admit(ip, Instant::now()) {
                    request.ignore();
                    continue;
                }
                let session = session.clone();
                let config = config.clone();
                let kick = kick.subscribe();
                sessions.spawn(async move {
                    let (conn, binding, init) = match timeout(CONNECT_TIMEOUT, begin(request)).await {
                        Ok(Ok(r)) => r,
                        Ok(Err(e)) => { debug!("invalid LAN request: {e:#}"); return None; }
                        Err(_) => return None,
                    };
                    if kick.has_changed().unwrap_or(true) {
                        return None;
                    }
                    let session_id = binding.session_id();
                    session(Incoming {
                        conn: conn.clone(),
                        origin: Origin::Lan { config, binding },
                        session_id,
                        init,
                        peer: Peer { ip, name: String::new() },
                        kick,
                        direct: None,
                        file_limit: None,
                    }).await;
                    // Dropping the last Connection immediately can discard an
                    // unacknowledged refusal (e.g. PairingRequired).
                    let _ = timeout(Duration::from_millis(500), conn.closed()).await;
                    Some(session_id)
                });
            }
        }
    }
    sessions.shutdown().await;
    drop(listeners);
    events.lan_addresses(Vec::new());
    events.offline();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_group_v6_and_expire() {
        let mut limits = Limits::default();
        let now = Instant::now();
        for _ in 0..24 {
            assert!(limits.admit("fd00::1".parse().unwrap(), now));
        }
        assert!(!limits.admit("fd00::2".parse().unwrap(), now));
        assert!(limits.admit("fd00:1::2".parse().unwrap(), now));
        assert!(limits.admit("fd00::1".parse().unwrap(), now + WINDOW));
    }
}
