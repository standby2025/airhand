//! Trust belongs to one host relay, not to the currently selected controller
//! relay or to whichever connection most recently succeeded.
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use airhand_link::LinkConfig;
use airhand_link::net::{Trust, TrustStore, format_fingerprint};
use anyhow::{Context, Result, ensure};
use toml_edit::{Table, value};

use super::{ServerChoice, checked_document, edit_at, last, location, path, relays};

type Fingerprint = [u8; 32];

/// TrustStore::load has no error channel. Never turn an error into `None`:
/// that would permit first use and send registration credentials to a stranger.
const REJECT: Fingerprint = [0; 32];

pub(super) fn tofu(table: &Table) -> Result<Option<Fingerprint>> {
    let Some(item) = table.get("tofu") else {
        return Ok(None);
    };
    let text = item.as_str().context("invalid relays.tofu")?;
    let fp = airhand_link::secure::unhex32(text)
        .filter(|fp| format_fingerprint(fp) == text)
        .context("invalid relays.tofu")?;
    Ok(Some(fp))
}

pub fn relay_link(choice: &ServerChoice) -> Arc<LinkConfig> {
    let (name, os) = crate::sysinfo::host_identity();
    let server = &choice.server;
    let link = choice
        .check()
        .and_then(|()| LinkConfig::new(server, &choice.fingerprint, &name, &os));
    let Ok(link) = link else {
        return Arc::new(LinkConfig {
            server: server.clone(),
            trust: Trust::Pinned(REJECT),
            name,
            os,
        });
    };
    if link.pinned() {
        return Arc::new(link);
    }
    let Some(path) = path() else {
        // Only isolated tests intentionally have no persistent host profile.
        #[cfg(test)]
        return Arc::new(link);
        #[cfg(not(test))]
        return Arc::new(LinkConfig {
            trust: Trust::Pinned(REJECT),
            ..link
        });
    };
    // Start with the host's verified snapshot, not a second disk read.
    let observed = last()
        .as_deref()
        .and_then(|text| expected(text, server).unwrap_or(Some(REJECT)));
    Arc::new(link.with_store(Arc::new(FileTrust {
        server: server.clone(),
        path,
        observed: Mutex::new(observed),
    })))
}

fn expected(text: &str, server: &str) -> Result<Option<Fingerprint>> {
    let doc = checked_document(text)?;
    let relay = relays::records(&doc)
        .find(|t| t["server"].as_str() == Some(server))
        .context("missing host relay")?;
    ensure!(
        relay["enabled"].as_bool() == Some(true) && relay["fingerprint"].as_str() == Some(""),
        "host relay settings changed"
    );
    tofu(relay)
}

struct FileTrust {
    server: String,
    path: PathBuf,
    observed: Mutex<Option<Fingerprint>>,
}

impl FileTrust {
    fn load_checked(&self, server: &str) -> Result<Option<Fingerprint>> {
        ensure!(server == self.server, "wrong host relay");
        let mut observed = self.observed.lock().unwrap();
        let text = location::text_at(&self.path)?.context("missing host configuration")?;
        let saved = expected(&text, server)?;
        ensure!(
            observed.is_none() || *observed == saved,
            "host relay trust changed"
        );
        *observed = saved;
        Ok(saved)
    }
}

impl TrustStore for FileTrust {
    fn load(&self, server: &str) -> Option<Fingerprint> {
        self.load_checked(server).unwrap_or(Some(REJECT))
    }

    fn save(&self, server: &str, fp: Fingerprint) {
        if let Err(e) = self.try_save(server, fp) {
            tracing::warn!("can't save the relay certificate fingerprint: {e:#}");
        }
    }

    fn try_save(&self, server: &str, fp: Fingerprint) -> Result<()> {
        ensure!(server == self.server, "wrong host relay");
        let mut observed = self.observed.lock().unwrap();
        edit_at(&self.path, |doc| {
            let relay = relays::active_mut(doc, server)?;
            ensure!(
                relay["fingerprint"].as_str() == Some(""),
                "host relay pin changed"
            );
            let saved = tofu(relay)?;
            ensure!(
                observed.is_none() || *observed == saved,
                "host relay trust changed"
            );
            if let Some(previous) = saved {
                *observed = Some(previous);
                ensure!(
                    previous == fp,
                    "another connection pinned a different certificate"
                );
            } else {
                relay["tofu"] = value(format_fingerprint(&fp));
            }
            Ok(())
        })
        .inspect_err(|_| {
            // Do not retry first use with a second certificate on a failed commit.
            observed.get_or_insert(REJECT);
        })?;
        *observed = Some(fp);
        Ok(())
    }
}
