use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

use anyhow::Result;

const STALL: Duration = Duration::from_secs(2);
const STABLE: Duration = Duration::from_secs(5);
const RETRIES: [Duration; 3] = [
    Duration::from_millis(100),
    Duration::from_millis(300),
    Duration::from_millis(900),
];

/// Cancellation belongs to the handle. Faults and heartbeats belong to just
/// one device, so even a late CPAL error cannot stop its replacement.
pub(super) struct Health {
    stopped: Arc<AtomicBool>,
    pulse: AtomicBool,
    error: OnceLock<cpal::StreamError>,
}

impl Health {
    pub fn new(stopped: Arc<AtomicBool>) -> Self {
        Self {
            stopped,
            pulse: AtomicBool::new(false),
            error: OnceLock::new(),
        }
    }

    pub fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    pub fn active(&self) -> bool {
        !self.stopped() && self.error.get().is_none()
    }

    pub fn pulse(&self) {
        self.pulse.store(true, Ordering::Relaxed);
    }

    pub fn fail(&self, error: cpal::StreamError) {
        let _ = self.error.set(error);
    }

    pub fn check(&self, last: &mut Instant, now: Instant) -> Option<&cpal::StreamError> {
        // Some backends stop requesting samples without reporting an error.
        // Silent callbacks are still heartbeats, unlike incoming packets.
        if self.pulse.swap(false, Ordering::Relaxed) {
            *last = now;
        } else if now.duration_since(*last) >= STALL {
            self.fail(cpal::StreamError::DeviceNotAvailable);
        }
        self.error.get()
    }
}

/// `play` consumes a device and returns its healthy lifetime on loss, or
/// `None` on shutdown. Only sustained playback restores the retry budget:
/// a device that always opens and then immediately dies must also give up.
pub(super) fn run<T>(
    stopped: &AtomicBool,
    ready: mpsc::SyncSender<Result<()>>,
    failed: impl Fn(),
    mut open: impl FnMut() -> Result<T>,
    mut play: impl FnMut(T) -> Option<Duration>,
    mut wait: impl FnMut(Duration),
) {
    let mut startup = Some(ready);
    let mut retries = RETRIES.into_iter();
    while !stopped.load(Ordering::Acquire) {
        match open() {
            Ok(device) => {
                if let Some(tx) = startup.take()
                    && tx.send(Ok(())).is_err()
                {
                    return;
                }
                let Some(healthy) = play(device) else {
                    return;
                };
                if healthy >= STABLE {
                    retries = RETRIES.into_iter();
                }
            }
            Err(error) => {
                if let Some(tx) = startup.take() {
                    let _ = tx.send(Err(error));
                    return;
                }
                tracing::warn!("reopening audio output: {error:#}");
            }
        }
        if stopped.load(Ordering::Acquire) {
            return;
        }
        let Some(delay) = retries.next() else {
            if !stopped.swap(true, Ordering::AcqRel) {
                failed();
            }
            return;
        };
        wait(delay);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn silent_callbacks_keep_device_alive_but_stalls_and_errors_retire_only_one() {
        let stopped = Arc::default();
        let device = Health::new(Arc::clone(&stopped));
        let mut last = Instant::now();
        let later = last + STALL;
        device.pulse();
        assert!(device.check(&mut last, later).is_none());
        assert!(device.check(&mut last, later + STALL).is_some());
        assert!(!device.active());
        let next = Health::new(Arc::clone(&stopped));
        device.fail(cpal::StreamError::DeviceNotAvailable);
        assert!(next.active());
        next.fail(cpal::StreamError::DeviceNotAvailable);
        assert!(!next.active());
        assert!(!stopped.load(Ordering::Acquire));
    }

    enum Device {
        Unavailable,
        Lost(Duration),
        Closed,
    }
    use Device::*;

    // Deterministic fake opens, device lifetimes and backoff. No sleeps or CPAL.
    fn simulate(devices: &[Device], cancel: bool) -> (bool, Vec<Duration>, usize) {
        let (ready, init) = mpsc::sync_channel(1);
        let stopped = AtomicBool::new(false);
        let failures = Cell::new(0);
        let mut waits = Vec::new();
        let mut devices = devices.iter();
        run(
            &stopped,
            ready,
            || failures.set(failures.get() + 1),
            || match devices.next().expect("unexpected open") {
                Unavailable => anyhow::bail!("no device"),
                Lost(after) => Ok(Some(*after)),
                Closed => Ok(None),
            },
            |lifetime| lifetime,
            |delay| {
                waits.push(delay);
                if cancel {
                    stopped.store(true, Ordering::Release);
                }
            },
        );
        assert!(devices.next().is_none());
        assert_eq!(
            stopped.load(Ordering::Acquire),
            cancel || failures.get() > 0
        );
        (init.try_recv().unwrap().is_ok(), waits, failures.get())
    }

    #[test]
    fn initial_open_error_and_drop_during_retry_do_not_notify() {
        assert_eq!(simulate(&[Unavailable], false), (false, vec![], 0));
        assert_eq!(simulate(&[Lost(STABLE)], true), (true, vec![RETRIES[0]], 0));
    }

    #[test]
    fn short_lived_reopens_exhaust_the_same_budget_and_notify_once() {
        let devices = [Lost(STABLE), Unavailable, Lost(Duration::ZERO), Unavailable];
        assert_eq!(simulate(&devices, false), (true, RETRIES.to_vec(), 1));
    }

    #[test]
    fn stable_recovery_restores_budget_for_a_later_device_change() {
        let devices = [Lost(STABLE), Unavailable, Lost(STABLE), Unavailable, Closed];
        let waits = [RETRIES[0], RETRIES[1]].repeat(2);
        assert_eq!(simulate(&devices, false), (true, waits, 0));
    }
}
