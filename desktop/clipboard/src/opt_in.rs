//! The transport starts dormant even when the window prefers sync on.
//! Only an eligible control window can start the exclusive local lease.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use airhand_link::controller::{Clip, ClipboardMode, ClipboardSync};
use airhand_link::files::RemoteOffer;

use crate::clipboard::ClipSync;

/// Pass the mode to `ControllerService::connect` and keep the control in the
/// interactive window. Both halves must be alive for synchronization.
pub fn opt_in() -> (ClipboardMode, ClipboardControl) {
    let state = Arc::new(Mutex::new(None));
    let control = ClipboardControl(Arc::downgrade(&state));
    let mode = ClipboardMode::Local {
        clipboard: Box::new(Session(state)),
        enabled: false,
    };
    (mode, control)
}

struct Session(Arc<Mutex<Option<Active>>>);

/// Window-owned permission to synchronize. Drop or disable on session changes.
pub struct ClipboardControl(Weak<Mutex<Option<Active>>>);

struct Active {
    sync: ClipSync,
    // Release exclusivity *after* dropping the old sync and its file offer.
    _lease: Lease,
}

struct Lease;
static TAKEN: AtomicBool = AtomicBool::new(false);

impl Drop for Lease {
    fn drop(&mut self) {
        crate::clipboard::discard_reads();
        TAKEN.store(false, Ordering::Release);
    }
}

impl ClipboardControl {
    /// Enable before sending `Command::ClipboardSync { enabled: true, .. }`;
    /// disable on command failure, session change or disconnect, and turn off link sync
    /// as well. Enabling fails if the session is gone or another owns the lease.
    /// Each new lease starts at the current sequence, not the last poll.
    #[must_use]
    pub fn set_enabled(&self, enabled: bool) -> bool {
        self.set_with(enabled, ClipSync::new)
    }

    fn set_with(&self, enabled: bool, start: impl FnOnce() -> ClipSync) -> bool {
        let Some(state) = self.0.upgrade() else {
            return !enabled;
        };
        let mut active = state.lock().unwrap();
        if !enabled {
            *active = None;
        } else if active.is_none() {
            if TAKEN.swap(true, Ordering::AcqRel) {
                return false;
            }
            let lease = Lease;
            *active = Some(Active {
                sync: start(),
                _lease: lease,
            });
        }
        true
    }

    pub fn is_enabled(&self) -> bool {
        self.0
            .upgrade()
            .is_some_and(|s| s.lock().unwrap().is_some())
    }

    #[cfg(target_os = "macos")]
    fn offer_key(&self) -> Option<u64> {
        self.0.upgrade()?.lock().unwrap().as_ref()?.sync.offer_key()
    }

    /// Whether this window's remote files can currently be accepted.
    #[cfg(target_os = "macos")]
    pub fn has_files(&self) -> bool {
        self.offer_key()
            .is_some_and(crate::clipfiles::macos::available)
    }

    /// Explicit user action on the main thread. Returns whether the folder
    /// chooser opened. Do not hold a session lock across the modal event loop.
    #[cfg(target_os = "macos")]
    pub fn choose_files(&self) -> bool {
        self.offer_key()
            .is_some_and(|key| crate::clipfiles::macos::choose(Some(key)))
    }
}

impl Drop for ClipboardControl {
    fn drop(&mut self) {
        let _ = self.set_enabled(false);
    }
}

impl ClipboardSync for Session {
    fn reset(&mut self) {
        if let Some(active) = self.0.lock().unwrap().as_mut() {
            crate::clipboard::discard_reads();
            active.sync = ClipSync::new();
        }
    }

    fn poll(&mut self) -> Option<Clip> {
        self.0.lock().unwrap().as_mut()?.sync.poll()
    }

    fn apply(&self, text: String) {
        if let Some(active) = self.0.lock().unwrap().as_ref() {
            active.sync.apply(text);
        }
    }

    fn apply_files(&self, offer: RemoteOffer) {
        if let Some(active) = self.0.lock().unwrap().as_ref() {
            active.sync.apply_files(offer);
        } else {
            offer.ready();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disabled_session() -> (Box<dyn ClipboardSync>, ClipboardControl) {
        let (mode, control) = opt_in();
        let ClipboardMode::Local {
            clipboard,
            enabled: false,
        } = mode
        else {
            panic!("the transport must wait for the window's clipboard lease");
        };
        (clipboard, control)
    }

    #[test]
    fn only_a_live_explicit_lease_observes_copies_and_reenabling_rebases() {
        let (mut a, first) = disabled_session();
        let (mut b, second) = disabled_session();
        // No OS access: disabled sessions have no ClipSync, even after reset.
        a.reset();
        assert_eq!(a.poll(), None);
        assert!(!first.is_enabled());
        assert!(first.set_with(true, || ClipSync::at_sequence(11, false)));
        assert!(first.set_with(true, || panic!("already enabled")));
        assert!(!second.set_with(true, || panic!("another session owns it")));
        assert_eq!(b.poll(), None);
        assert!(first.set_enabled(false));
        assert_eq!(a.poll(), None);
        assert!(first.set_with(true, || ClipSync::at_sequence(23, false)));
        let state = first.0.upgrade().unwrap();
        assert!(!state.lock().unwrap().as_mut().unwrap().sync.changed(23));
        assert!(state.lock().unwrap().as_mut().unwrap().sync.changed(24));
        drop(state);
        drop(a);
        assert!(!first.set_with(true, || panic!("disconnected")));
        assert!(second.set_with(true, || ClipSync::at_sequence(39, false)));
        drop(first);
        assert!(second.is_enabled());
        drop(second);
        assert_eq!(b.poll(), None);
    }
}
