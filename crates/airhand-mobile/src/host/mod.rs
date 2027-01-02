//! One MediaProjection / ReplayKit broadcast, one pair of media hubs and
//! one registration per enabled relay plus an optional LAN listener. Only
//! native capture state is global. Sessions and credentials are per registration.

pub mod audio;
mod registration;
mod riv;
pub use riv::Pixels;
mod session;
pub mod video;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use airhand_link::host::{HostCmd, Outbox};
use airhand_link::lan;
use airhand_proto::session::{
    Codec, DisplayInfo, EncoderInfo, HostMsg, Notice, Platform, SystemAction,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use tokio::sync::watch;

use crate::queue::Queue;
use registration::Registration;
pub use registration::{RelayConfig, SavedCode};

/// `relays` includes only the enabled registrations, including LAN if selected.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostConfig {
    pub relays: Vec<RelayConfig>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub os: String,
    pub version: String,
    pub displays: Vec<DisplayInfo>,
    pub codecs: Vec<Codec>,
    pub input: bool,
    #[serde(default)]
    pub view_only: bool,
    #[serde(default)]
    pub touch: bool,
    #[serde(default)]
    pub actions: Vec<SystemAction>,
    #[serde(default = "default_platform")]
    pub platform: Platform,
}

fn default_platform() -> Platform {
    Platform::Android
}

/// A token identifies one activation of an address, not a credential. Never
/// apply a delayed button press to a new registration at that same address.
#[derive(Deserialize)]
#[serde(
    tag = "op",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Op {
    SetRelays {
        relays: Vec<RelayConfig>,
        name: Option<String>,
    },
    KickAll {
        server: Option<String>,
        token: Option<String>,
    },
    NewCode {
        server: String,
        token: String,
    },
    NewPairingCode {
        server: String,
        token: String,
    },
    ForgetPaired {
        server: String,
        token: String,
    },
    Displays {
        displays: Vec<DisplayInfo>,
    },
    Encoder {
        info: EncoderInfo,
    },
    Permissions {
        input: bool,
    },
    ViewOnly {
        on: bool,
    },
    Capture {
        failure: Option<String>,
    },
    Audio {
        failure: Option<String>,
    },
    Clipboard {
        server: String,
        token: String,
        text: String,
    },
    OfferFiles {
        server: String,
        token: String,
        files: Vec<crate::files::FdFile>,
    },
}

struct Info {
    hostname: String,
    os: String,
    version: String,
    displays: Vec<DisplayInfo>,
    codecs: Vec<Codec>,
    encoder: Option<EncoderInfo>,
    input: bool,
    touch: bool,
    actions: Vec<SystemAction>,
    capture_failure: Option<String>,
    platform: Platform,
}

impl Info {
    fn shown(&self) -> Vec<airhand_proto::session::DisplayStream> {
        self.displays
            .first()
            .map(|d| airhand_proto::session::DisplayStream::initial(d.index))
            .into_iter()
            .collect()
    }
}

struct Shared {
    info: Mutex<Info>,
    events: Arc<Queue<String>>,
    video: video::VideoHub,
    audio: audio::AudioHub,
    view_only: watch::Sender<bool>,
}

pub struct Host {
    shared: Arc<Shared>,
    registrations: Mutex<HashMap<String, Registration>>,
}

impl Host {
    pub fn start(cfg: HostConfig) -> Result<Arc<Self>> {
        ensure!(!cfg.relays.is_empty(), "no sharing route enabled");
        let (host, relays) = Self::capture(cfg);
        host.set_relays(relays, None)?;
        Ok(host)
    }

    fn capture(cfg: HostConfig) -> (Arc<Self>, Vec<RelayConfig>) {
        let events = Arc::new(Queue::new(1024));
        let ios = cfg.platform == Platform::Ios;
        let video = video::VideoHub::new(events.clone(), &cfg.codecs);
        let shared = Arc::new(Shared {
            info: Mutex::new(Info {
                hostname: cfg.name,
                os: cfg.os,
                version: cfg.version,
                displays: cfg.displays,
                codecs: cfg.codecs,
                encoder: None,
                input: !ios && cfg.input,
                touch: !ios && cfg.touch,
                actions: if ios { Vec::new() } else { cfg.actions },
                capture_failure: None,
                platform: cfg.platform,
            }),
            video,
            audio: audio::AudioHub::new(events.clone()),
            events,
            view_only: watch::Sender::new(cfg.view_only || ios),
        });
        let host = Arc::new(Self {
            shared,
            registrations: Mutex::default(),
        });
        (host, cfg.relays)
    }

    pub fn poll_event(&self, timeout: Duration) -> Option<String> {
        self.shared.events.pop(timeout)
    }

    pub fn video_hub(&self) -> &video::VideoHub {
        &self.shared.video
    }

    pub fn audio_hub(&self) -> &audio::AudioHub {
        &self.shared.audio
    }

    /// Polling, capture and encoder threads hold temporary `Arc`s. Revoke
    /// the routes at hostStop, not when the last outstanding poll returns.
    pub fn stop(&self) {
        let mut active = self.registrations.lock().unwrap();
        self.shared.events.close();
        active.clear();
    }

    fn set_relays(&self, relays: Vec<RelayConfig>, name: Option<String>) -> Result<()> {
        let mut active = self.registrations.lock().unwrap();
        ensure!(!self.shared.events.is_closed(), "host is stopped");
        let mut info = self.shared.info.lock().unwrap();
        let hostname = name.as_ref().unwrap_or(&info.hostname);
        // Validate the entire snapshot before tearing down anything. Existing
        // tokens keep their live pairing budget, transport and reclaim state.
        let additions = registration::prepare(&active, &relays, hostname, &info.os)?;
        if let Some(name) = name {
            info.hostname = name;
        }
        drop(info);
        active.retain(|server, reg| {
            relays
                .iter()
                .any(|r| &r.server == server && reg.matches(&r.token))
        });
        for prepared in additions {
            let server = prepared.link.server.clone();
            active.insert(server, Registration::start(self.shared.clone(), prepared));
        }
        Ok(())
    }

    fn target(&self, server: &str, token: &str, run: impl FnOnce(&Registration)) -> Result<()> {
        let active = self.registrations.lock().unwrap();
        let reg = active
            .get(server)
            .filter(|r| r.matches(token))
            .context("stale host registration")?;
        run(reg);
        Ok(())
    }

    fn broadcast(&self, msg: HostMsg) {
        let encoded = Outbox::encode(&msg);
        for reg in self.registrations.lock().unwrap().values() {
            let _ = reg.relay.broadcast.send(encoded.clone());
        }
    }

    /// Android chooses the sole eligible registration before opening files.
    /// Never redirect an offer if the recipient changed in the meantime.
    fn clipboard_target(
        &self,
        server: &str,
        token: &str,
        send: impl FnOnce(&registration::Relay),
    ) -> Result<()> {
        ensure!(!*self.shared.view_only.borrow(), "host is view only");
        let active = self.registrations.lock().unwrap();
        let target = active
            .get(server)
            .filter(|r| r.matches(token) && r.relay.controlling())
            .context("clipboard target is no longer active")?;
        ensure!(
            !active
                .iter()
                .any(|(s, r)| s != server && r.relay.controlling()),
            "ambiguous clipboard target"
        );
        send(&target.relay);
        Ok(())
    }

    pub fn call(&self, json: &str) -> Result<()> {
        let op: Op = serde_json::from_str(json).context("invalid host operation")?;
        let sh = &self.shared;
        match op {
            Op::SetRelays { relays, name } => self.set_relays(relays, name)?,
            Op::KickAll {
                server: None,
                token: None,
            } => {
                for reg in self.registrations.lock().unwrap().values() {
                    reg.send(HostCmd::KickAll);
                }
            }
            Op::KickAll {
                server: Some(server),
                token: Some(token),
            } => {
                self.target(&server, &token, |r| r.send(HostCmd::KickAll))?;
            }
            Op::KickAll { .. } => anyhow::bail!("incomplete host relay target"),
            Op::NewCode { server, token } => {
                ensure!(server != lan::NAMESPACE, "LAN has no control code");
                self.target(&server, &token, |r| r.send(HostCmd::NewCode))?
            }
            Op::NewPairingCode { server, token } => {
                self.target(&server, &token, |r| r.relay.pairing.new_code())?
            }
            Op::ForgetPaired { server, token } => {
                self.target(&server, &token, |r| r.relay.pairing.forget())?
            }
            Op::Displays { displays } => {
                let mut info = sh.info.lock().unwrap();
                if info.displays != displays {
                    info.displays = displays.clone();
                    let shown = info.shown();
                    drop(info);
                    self.broadcast(HostMsg::Displays { displays, shown });
                }
            }
            Op::Encoder { info: e } => {
                sh.video.reset_config();
                sh.info.lock().unwrap().encoder = Some(e.clone());
                self.broadcast(HostMsg::Encoder(e));
            }
            Op::ViewOnly { on } => {
                if sh.info.lock().unwrap().platform != Platform::Ios {
                    sh.view_only.send_replace(on);
                }
            }
            Op::Permissions { input } => {
                let mut info = sh.info.lock().unwrap();
                if info.input != input && info.platform != Platform::Ios {
                    info.input = input;
                    drop(info);
                    self.broadcast(HostMsg::Notice(Some(Notice::MissingPermissions {
                        screen: false,
                        input: !input,
                    })));
                }
            }
            Op::Capture { failure } => {
                let mut info = sh.info.lock().unwrap();
                if info.capture_failure != failure {
                    info.capture_failure = failure.clone();
                    drop(info);
                    self.broadcast(HostMsg::Notice(Some(match failure {
                        Some(detail) => Notice::CaptureFailed { detail },
                        None => Notice::CaptureRecovered,
                    })));
                }
            }
            Op::Audio { failure } => sh.audio.set_failure(failure),
            Op::Clipboard {
                server,
                token,
                text,
            } => {
                if !text.is_empty() && text.len() <= airhand_proto::session::MAX_CLIPBOARD_TEXT {
                    self.clipboard_target(&server, &token, |relay| {
                        let _ = relay
                            .broadcast
                            .send(Outbox::encode(&HostMsg::Clipboard { text }));
                    })?;
                }
            }
            Op::OfferFiles {
                server,
                token,
                files,
            } => {
                // Take ownership even when there is no eligible recipient.
                let provider = Arc::new(crate::files::FdFiles::new(files));
                ensure!(!provider.is_empty(), "no files to offer");
                self.clipboard_target(&server, &token, |relay| relay.offer(provider))?;
            }
        }
        Ok(())
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests;
