//! Only these public settings cross the management boundary. A relay's
//! credentials, remembered certificate and portal grants never do.
use airhand_profile::{MAX_RELAYS, address};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, value};

use super::edit;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerChoice {
    pub server: String,
    /// Canonical SHA-256 pin, or empty for trust on first use.
    pub fingerprint: String,
}

impl ServerChoice {
    pub fn new(server: &str, fingerprint: &str) -> Result<Self> {
        // Use the same address() and pin normalization as the controller,
        // without opening or consulting the controller account.
        let relay = airhand_profile::Relay::new("", server, fingerprint)?;
        ensure!(
            relay.server != airhand_link::lan::NAMESPACE,
            "reserved host namespace"
        );
        Ok(Self {
            server: relay.server,
            fingerprint: relay.fingerprint,
        })
    }

    pub(super) fn check(&self) -> Result<()> {
        ensure!(
            Self::new(&self.server, &self.fingerprint)? == *self,
            "noncanonical host relay settings"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostRelay {
    pub choice: ServerChoice,
    pub enabled: bool,
}

impl HostRelay {
    pub(super) fn read(t: &Table) -> Result<Self> {
        let field = |key: &str| {
            t.get(key)
                .and_then(Item::as_str)
                .with_context(|| format!("missing or invalid relays.{key}"))
        };
        let choice = ServerChoice {
            server: field("server")?.to_owned(),
            fingerprint: field("fingerprint")?.to_owned(),
        };
        choice
            .check()
            .map_err(|_| anyhow::anyhow!("invalid relay settings in config.toml"))?;
        Ok(Self {
            choice,
            enabled: t
                .get("enabled")
                .and_then(Item::as_bool)
                .context("missing or invalid relays.enabled")?,
        })
    }

    fn table(&self) -> Table {
        let mut table = Table::new();
        table["server"] = value(&self.choice.server);
        table["fingerprint"] = value(&self.choice.fingerprint);
        table["enabled"] = value(self.enabled);
        table
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayChange {
    pub server: String,
    pub expected: Option<HostRelay>,
    pub replacement: Option<HostRelay>,
}

impl RelayChange {
    /// Called on both sides of the runtime/storage boundary. In particular,
    /// reject an invalid pipe request before it could disconnect a session.
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.server != airhand_link::lan::NAMESPACE && address(&self.server)? == self.server,
            "noncanonical relay address"
        );
        for relay in self.expected.iter().chain(&self.replacement) {
            relay.choice.check()?;
            ensure!(
                relay.choice.server == self.server,
                "cannot move a host identity to another relay"
            );
        }
        Ok(())
    }
}

/// In a checked document the only alternative to an array of tables is `[]`.
pub(super) fn records(doc: &DocumentMut) -> impl Iterator<Item = &Table> {
    doc["relays"].as_array_of_tables().into_iter().flatten()
}

/// Never create a relay implicitly on a late callback, or use a list index
/// remembered before another relay was removed.
pub(super) fn active_mut<'a>(doc: &'a mut DocumentMut, server: &str) -> Result<&'a mut Table> {
    doc["relays"]
        .as_array_of_tables_mut()
        .and_then(|relays| {
            relays.iter_mut().find(|t| {
                t["server"].as_str() == Some(server) && t["enabled"].as_bool() == Some(true)
            })
        })
        .context("host relay removed or disabled")
}

/// Compare and change one address on disk. Runtime changes are the caller's
/// responsibility, and must follow a successful commit.
pub fn apply_relay_change(change: &RelayChange) -> Result<()> {
    change.validate()?;
    edit(|doc| apply(doc, change))
}

fn apply(doc: &mut DocumentMut, change: &RelayChange) -> Result<()> {
    let current = records(doc)
        .enumerate()
        .find(|(_, t)| t["server"].as_str() == Some(change.server.as_str()))
        .map(|(index, t)| HostRelay::read(t).map(|relay| (index, relay)))
        .transpose()?;
    ensure!(
        current.as_ref().map(|(_, relay)| relay) == change.expected.as_ref(),
        "host relay changed; reload before saving"
    );
    if change.expected == change.replacement {
        return Ok(());
    }
    match (current, &change.replacement) {
        (None, Some(new)) => {
            if let Some(relays) = doc["relays"].as_array_of_tables_mut() {
                ensure!(relays.len() < MAX_RELAYS, "too many host relays");
                relays.push(new.table());
            } else {
                // Drop the key's `relays = []` formatting, which would
                // otherwise repeat before every array-of-tables header.
                let mut table = new.table();
                if let Some(prefix) = doc.key("relays").and_then(|key| key.leaf_decor().prefix()) {
                    table.decor_mut().set_prefix(prefix.clone());
                }
                doc.remove("relays");
                doc.insert(
                    "relays",
                    Item::ArrayOfTables(ArrayOfTables::from_iter([table])),
                );
            }
        }
        (Some((i, old)), Some(new)) => {
            let table = doc["relays"][i]
                .as_table_mut()
                .context("invalid host relay")?;
            if old.choice.fingerprint != new.choice.fingerprint {
                // Clearing an explicit pin must not silently reset trust.
                if new.choice.fingerprint.is_empty() {
                    table["tofu"] = value(old.choice.fingerprint);
                } else {
                    table.remove("tofu");
                }
                table["fingerprint"] = value(&new.choice.fingerprint);
            }
            if old.enabled != new.enabled {
                table["enabled"] = value(new.enabled);
            }
        }
        (Some((i, _)), None) => {
            let relays = doc["relays"]
                .as_array_of_tables_mut()
                .context("invalid host relays")?;
            let removed = relays.remove(i);
            if relays.is_empty() {
                doc.remove("relays");
                doc.insert("relays", value(Array::new()));
            }
            // On Unix the file banner belongs to the first table, not a
            // top-level preference. Keep it without moving relay comments.
            if removed
                .decor()
                .prefix()
                .and_then(|p| p.as_str())
                .is_some_and(|p| p.starts_with("# Airhand"))
            {
                doc.decor_mut().set_prefix(super::header());
            }
        }
        (None, None) => return Ok(()),
    }
    #[cfg(target_os = "linux")]
    super::wayland::invalidate(&change.server);
    Ok(())
}
