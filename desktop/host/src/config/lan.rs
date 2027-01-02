//! The listener has one stable credential scope, independent of its port
//! and of the number of addresses currently assigned to this machine.
use airhand_link::lan::{DEFAULT_PORT, NAMESPACE};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use toml_edit::{DocumentMut, Item, Table, value};

use super::{edit, relays};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LanSettings {
    pub enabled: bool,
    pub port: u16,
}

impl Default for LanSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            port: DEFAULT_PORT,
        }
    }
}

impl LanSettings {
    pub(super) fn read(doc: &DocumentMut) -> Result<Self> {
        let Some(item) = doc.get("lan") else {
            return Ok(Self::default());
        };
        let table = item.as_table().context("expected [lan] in config.toml")?;
        for field in [
            "server",
            "fingerprint",
            "server_fp",
            "server_trust",
            "tofu",
            "code",
        ] {
            ensure!(!table.contains_key(field), "unexpected lan.{field}");
        }
        let enabled = table
            .get("enabled")
            .and_then(Item::as_bool)
            .context("missing or invalid lan.enabled")?;
        let port = match table.get("port") {
            None => DEFAULT_PORT,
            Some(v) => v
                .as_integer()
                .and_then(|n| u16::try_from(n).ok())
                .filter(|n| *n != 0)
                .context("invalid lan.port")?,
        };
        Ok(Self { enabled, port })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LanChange {
    pub expected: LanSettings,
    pub replacement: LanSettings,
}

impl LanChange {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.expected.port != 0 && self.replacement.port != 0,
            "invalid LAN port"
        );
        Ok(())
    }
}

pub(crate) fn apply_lan_change(change: LanChange) -> Result<()> {
    change.validate()?;
    edit(|doc| {
        ensure!(
            LanSettings::read(doc)? == change.expected,
            "LAN settings changed; reload before saving"
        );
        let table = doc.entry("lan").or_insert_with(toml_edit::table);
        table["enabled"] = value(change.replacement.enabled);
        table["port"] = value(i64::from(change.replacement.port));
        #[cfg(target_os = "linux")]
        super::wayland::invalidate(NAMESPACE);
        Ok(())
    })
}

/// Shared credential writers (including Wayland grants) may only update a
/// live endpoint. Reclaim codes and TLS pins still use relays::active_mut.
pub(super) fn active_host<'a>(doc: &'a mut DocumentMut, server: &str) -> Result<&'a mut Table> {
    if server == NAMESPACE {
        return doc
            .get_mut("lan")
            .and_then(Item::as_table_mut)
            .filter(|t| t.get("enabled").and_then(Item::as_bool) == Some(true))
            .context("LAN sharing disabled");
    }
    relays::active_mut(doc, server)
}
