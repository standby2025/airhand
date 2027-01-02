//! AppKit/GameController and SDL's joystick subsystem are serviced on the
//! foreground UI loop. Never start an independent background input listener.
use super::{Pad, SLOTS, Sample, neutralize};
use std::cell::Cell;
use std::time::{Duration, Instant};

#[cfg(not(windows))]
use {
    super::changes, airhand_proto::session::InputEvent, anyhow::Result,
    raw_window_handle::WindowHandle,
};
#[cfg(not(windows))]
#[cfg_attr(target_os = "macos", path = "macos.rs")]
#[cfg_attr(target_os = "linux", path = "linux.rs")]
mod backend;

#[derive(Default)]
struct Motors {
    requested: [Cell<[u8; 2]>; SLOTS],
    playing: [Option<([u8; 2], Instant)>; SLOTS],
}

impl Motors {
    fn request(&self, pad: u8, large: u8, small: u8) {
        if let Some(slot) = self.requested.get(pad as usize) {
            slot.set([large, small]);
        }
    }

    fn update(
        &mut self,
        before: &Sample,
        now: &Sample,
        time: Instant,
        mut play: impl FnMut(usize, [u8; 2]),
    ) {
        for i in 0..SLOTS {
            // Detach closes the old device in the backend. Never start a
            // replacement with requests sent for its predecessor.
            if before[i].is_none() || now[i].is_none() {
                self.requested[i].set([0, 0]);
                self.playing[i] = None;
                continue;
            }
            let levels = self.requested[i].get();
            if levels == [0, 0] {
                if self.playing[i].take().is_some() {
                    play(i, levels);
                }
            } else if self.playing[i].is_none_or(|(old, until)| levels != old || time >= until) {
                // Native effects expire even if the UI stalls.
                play(i, levels);
                self.playing[i] = Some((levels, time + Duration::from_millis(500)));
            }
        }
    }
}

#[cfg(not(windows))]
pub struct Gamepads {
    devices: backend::Devices,
    send: Box<dyn Fn(Vec<InputEvent>)>,
    motors: Motors,
    sent: Sample,
    first: bool,
}

#[cfg(not(windows))]
impl Gamepads {
    pub fn start(
        parent: WindowHandle<'_>,
        send: impl Fn(Vec<InputEvent>) + 'static,
    ) -> Result<Self> {
        Ok(Self {
            devices: backend::Devices::open(parent)?,
            send: Box::new(send),
            motors: Motors::default(),
            sent: [None; SLOTS],
            first: true,
        })
    }

    pub fn rumble(&self, pad: u8, large: u8, small: u8) {
        self.motors.request(pad, large, small);
    }

    pub fn poll(&mut self) -> Result<()> {
        let sample = self.devices.sample()?;
        self.motors
            .update(&self.sent, &sample, Instant::now(), |i, levels| {
                self.devices.rumble(i, levels)
            });
        let events = changes(&mut self.sent, sample, self.first);
        self.first = false;
        if !events.is_empty() {
            (self.send)(events);
        }
        Ok(())
    }
}

#[cfg(not(windows))]
impl Drop for Gamepads {
    fn drop(&mut self) {
        // Closing the backend then stops the local motors.
        let events = neutralize(&mut self.sent);
        if !events.is_empty() {
            (self.send)(events);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rumble_coalesces_refreshes_and_never_crosses_a_disconnect() {
        let mut motors = Motors::default();
        let empty = [None; SLOTS];
        let mut pads = empty;
        pads[1] = Some(Pad::default());
        let now = Instant::now();
        let mut calls = vec![];
        let mut play = |i, levels| calls.push((i, levels));
        motors.request(1, 1, 2);
        motors.update(&empty, &pads, now, &mut play);
        motors.request(4, 255, 255);
        motors.request(1, 42, 0);
        motors.request(1, 5, 222);
        motors.update(&pads, &pads, now, &mut play);
        motors.update(&pads, &pads, now, &mut play);
        motors.update(&pads, &pads, now + Duration::from_secs(1), &mut play);
        motors.request(1, 0, 0);
        motors.update(&pads, &pads, now, &mut play);
        motors.request(1, 255, 255);
        motors.update(&pads, &empty, now, &mut play);
        motors.update(&empty, &pads, now, &mut play);
        motors.update(&pads, &pads, now, &mut play);
        assert_eq!(calls, [(1, [5, 222]), (1, [5, 222]), (1, [0, 0])]);
    }

    #[test]
    fn disarm_neutralizes_controls_without_a_spurious_unplug() {
        let mut sent = [None; SLOTS];
        sent[2] = Some(Pad {
            buttons: 1,
            ..Pad::default()
        });
        assert!(matches!(
            neutralize(&mut sent).as_slice(),
            [airhand_proto::session::InputEvent::Gamepad {
                pad: 2,
                buttons: 0,
                ..
            }]
        ));
        assert!(neutralize(&mut sent).is_empty());
    }
}
