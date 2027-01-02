//! Controller relay edits never affect host registration. Removing an entry
//! or clearing its explicit pin keeps per-address trust and devices intact.
use crate::{Profile, State, address, pin};
use airhand_link::net::{format_fingerprint, parse_fingerprint};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Relay {
    pub name: String,
    pub server: String,
    pub fingerprint: String,
}

impl Relay {
    /// Validate a display name, canonical address and optional explicit pin.
    pub fn new(name: &str, server: &str, fingerprint: &str) -> Result<Self> {
        let name = name.trim();
        ensure!(
            name.chars().count() <= 60 && !name.chars().any(char::is_control),
            "invalid relay name"
        );
        Ok(Self {
            name: name.to_owned(),
            server: address(server)?,
            fingerprint: pin(fingerprint)?,
        })
    }
}

impl State {
    pub(super) fn relay(&self, server: &str) -> Option<&Relay> {
        self.relays.iter().find(|r| r.server == server)
    }

    fn put_relay(&mut self, index: Option<usize>, relay: Relay, select: bool) -> Result<()> {
        self.expected(&relay.server)?;
        if let Some(fp) = parse_fingerprint(&relay.fingerprint)? {
            self.remembered.insert(relay.server.clone(), fp);
        }
        if select || index.is_none_or(|i| self.relays[i].server == self.selected) {
            self.selected.clone_from(&relay.server);
        }
        if let Some(i) = index {
            self.relays[i] = relay;
        } else {
            self.relays.push(relay);
        }
        Ok(())
    }
}

impl Profile {
    fn revise_relays(
        &mut self,
        select: bool,
        change: impl FnOnce(&mut State) -> Result<()>,
    ) -> Result<()> {
        let mut state = self.store.edit_relays(self.relay_revision, change)?;
        if select || state.relays.is_empty() {
            self.runtime_override = None;
        }
        self.refresh_relays(&mut state);
        Ok(())
    }

    /// Add and select, edit in place, or delete the exact entry opened in the
    /// editor. Selection follows an address change; deleting the selected relay
    /// selects the first remaining entry, or none. All changes commit together.
    pub fn edit_relay(
        &mut self,
        original: Option<&Relay>,
        replacement: Option<Relay>,
    ) -> Result<()> {
        let select = original.is_none_or(|r| r.server == self.server);
        self.revise_relays(select, |state| {
            let index = original
                .map(|old| {
                    state
                        .relays
                        .iter()
                        .position(|r| r == old)
                        .context("relay changed; reopen the editor")
                })
                .transpose()?;
            if let Some(new) = replacement {
                let relay = Relay::new(&new.name, &new.server, &new.fingerprint)?;
                return state.put_relay(index, relay, select);
            }
            let removed = state
                .relays
                .remove(index.context("missing relay to remove")?);
            if removed.server == state.selected {
                state.selected = state
                    .relays
                    .first()
                    .map(|r| r.server.clone())
                    .unwrap_or_default();
            }
            Ok(())
        })
    }

    /// Insert or update by address, preserving the display name, and select.
    pub fn set_server(&mut self, server: &str, fingerprint: &str) -> Result<()> {
        let mut relay = Relay::new("", server, fingerprint)?;
        self.revise_relays(true, |state| {
            let index = state.relays.iter().position(|r| r.server == relay.server);
            if let Some(i) = index {
                relay.name.clone_from(&state.relays[i].name);
            }
            state.put_relay(index, relay, true)
        })
    }

    /// Persist the user's selection without changing the list or any pins.
    pub fn use_relay(&mut self, server: &str) -> Result<()> {
        let server = address(server)?;
        self.revise_relays(true, |state| {
            ensure!(state.relay(&server).is_some(), "unknown relay");
            state.expected(&server)?;
            state.selected = server;
            Ok(())
        })
    }

    /// One locked read for the entire settings screen, not one DPAPI call per relay.
    pub fn relay_settings(&self) -> Result<Vec<(Relay, Option<String>)>> {
        let state = self.current()?;
        state.check_relay_revision(self.relay_revision)?;
        Ok(state
            .relays
            .iter()
            .map(|r| {
                let fp = state
                    .remembered
                    .get(&r.server)
                    .filter(|_| r.fingerprint.is_empty())
                    .map(format_fingerprint);
                (r.clone(), fp)
            })
            .collect())
    }
}
