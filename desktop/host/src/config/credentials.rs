//! Private, per-address host state. Only the hosting account opens these
//! records; the installer and tray can validate their shape without decryption.
pub use airhand_link::host::{Paired, PairingState};
use airhand_profile::timestamp;
use airhand_proto::signal::Reclaim;
use anyhow::{Context, Result, ensure};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};

use super::{HostRelay, LanSettings, edit, lan::active_host, relays, secret};

#[derive(Clone, Default)]
pub struct HostSecurity {
    pub key: Option<[u8; 32]>,
    pub pairing: PairingState,
}

#[derive(Clone)]
pub struct SavedRelay {
    pub relay: HostRelay,
    pub code: Option<Reclaim>,
    pub security: HostSecurity,
}

#[derive(Default)]
pub struct SavedHosts {
    pub relays: Vec<SavedRelay>,
    pub lan: LanSettings,
    pub lan_security: HostSecurity,
}

/// The document already passed public validation. An unreadable credential is
/// never equivalent to an absent one, even on a currently disabled relay.
pub(super) fn read_all(doc: &DocumentMut) -> Result<SavedHosts> {
    Ok(SavedHosts {
        relays: relays::records(doc).map(read).collect::<Result<_>>()?,
        lan: LanSettings::read(doc)?,
        lan_security: doc
            .get("lan")
            .and_then(Item::as_table)
            .map(|table| read_security(table, airhand_link::lan::NAMESPACE))
            .transpose()?
            .unwrap_or_default(),
    })
}

fn read(t: &Table) -> Result<SavedRelay> {
    let relay = HostRelay::read(t)?;
    let server = &relay.choice.server;
    let mut code = None;
    if let Some(saved) = t.get("code")
        && let Some(n) = saved.get("code").and_then(Item::as_integer)
    {
        let secret = saved
            .get("secret")
            .and_then(Item::as_str)
            .and_then(|text| secret::open_reclaim(server, text).ok())
            .context("cannot read reserved host code for this account")?;
        code = Some(Reclaim {
            code: n.try_into()?,
            secret,
        });
    }
    Ok(SavedRelay {
        security: read_security(t, server)?,
        relay,
        code,
    })
}

fn read_security(t: &Table, server: &str) -> Result<HostSecurity> {
    let mut security = HostSecurity::default();
    if let Some(host) = t.get("host") {
        if let Some(key) = host.get("key") {
            security.key = Some(open_key(server, key)?);
        }
        if let Some(pairing) = host.get("pairing") {
            security.pairing.code = pairing
                .as_str()
                .and_then(|text| secret::open_bytes(server, text, secret::Kind::Pairing).ok())
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .and_then(|text| airhand_proto::parse_pairing(&text))
                .context("cannot read host pairing for this account")?;
        }
        security.pairing.locked = host
            .get("pairing_locked")
            .and_then(Item::as_bool)
            .unwrap_or(false);
    }
    if let Some(peers) = t.get("paired").and_then(Item::as_array_of_tables) {
        for peer in peers {
            security.pairing.paired.push(Paired {
                key: peer["key"]
                    .as_str()
                    .context("invalid paired key")?
                    .trim()
                    .to_ascii_lowercase(),
                name: peer
                    .get("name")
                    .and_then(Item::as_str)
                    .unwrap_or_default()
                    .chars()
                    .take(64)
                    .collect(),
                since: peer
                    .get("since")
                    .and_then(Item::as_datetime)
                    .and_then(timestamp::to_unix_millis)
                    .unwrap_or_default(),
            });
        }
    }
    Ok(security)
}

fn open_key(server: &str, item: &Item) -> Result<[u8; 32]> {
    item.as_str()
        .and_then(|text| secret::open_bytes(server, text, secret::Kind::HostKey).ok())
        .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
        .filter(|key| *key != [0; 32])
        .context("cannot read host identity for this account")
}

/// `None` releases this relay's code only. Preserve any unrelated fields.
pub fn save_code(server: &str, code: Option<Reclaim>) -> Result<()> {
    edit(|doc| {
        let relay = relays::active_mut(doc, server)?;
        if let Some(r) = code {
            let table = relay.entry("code").or_insert_with(toml_edit::table);
            table["code"] = value(i64::from(r.code));
            table["secret"] = value(secret::seal_reclaim(server, &r.secret)?);
        } else if let Some(table) = relay.get_mut("code").and_then(Item::as_table_mut) {
            table.remove("code");
            table.remove("secret");
            if table.is_empty() {
                relay.remove("code");
            }
        }
        Ok(())
    })
}

/// An identity and its grants must survive (or fail) together. A delayed
/// retry must not transfer grants to a replacement identity.
pub fn save_security(server: &str, key: &[u8; 32], state: &PairingState) -> Result<()> {
    ensure!(*key != [0; 32], "invalid host identity");
    ensure!(
        airhand_proto::parse_pairing(&state.code).is_some(),
        "invalid host pairing code"
    );
    ensure!(
        state.paired.len() <= airhand_link::host::pairing::MAX_PAIRED,
        "too many paired records"
    );
    edit(|doc| {
        let relay = active_host(doc, server)?;
        let host = relay.entry("host").or_insert_with(toml_edit::table);
        if let Some(old) = host.get("key") {
            ensure!(open_key(server, old)? == *key, "host identity changed");
        } else {
            host["key"] = value(secret::seal_bytes(server, key, secret::Kind::HostKey)?);
        }
        host["pairing"] = value(secret::seal_bytes(
            server,
            state.code.as_bytes(),
            secret::Kind::Pairing,
        )?);
        host["pairing_locked"] = value(state.locked);
        put_paired(doc, server, &state.paired)
    })
}

/// Carry forward extensions (including portal grants) only for the same
/// controller key in the same relay, never by name or array position.
pub(super) fn put_paired(doc: &mut DocumentMut, server: &str, list: &[Paired]) -> Result<()> {
    #[cfg(target_os = "linux")]
    let mode = super::wayland::Mode::read(doc);
    let relay = active_host(doc, server)?;
    let old = relay.get("paired").and_then(Item::as_array_of_tables);
    let mut peers = ArrayOfTables::new();
    for p in list {
        let mut t = old
            .and_then(|peers| {
                peers.iter().find(|peer| {
                    peer["key"]
                        .as_str()
                        .is_some_and(|key| key.trim().eq_ignore_ascii_case(p.key.trim()))
                })
            })
            .cloned()
            .unwrap_or_default();
        t["key"] = value(&p.key);
        t["name"] = value(&p.name);
        if let Some(dt) = timestamp::from_unix_millis(p.since) {
            t["since"] = value(dt);
        } else {
            t.remove("since");
        }
        peers.push(t);
    }
    #[cfg(target_os = "linux")]
    super::wayland::keep_grants(server, mode, &mut peers);
    if peers.is_empty() {
        relay.remove("paired");
    } else {
        relay["paired"] = Item::ArrayOfTables(peers);
    }
    Ok(())
}
