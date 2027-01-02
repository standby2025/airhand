//! Latest-only Metal mailbox. Retain one validated picture across a hide or
//! drawable resize, but hand its timing ticket to the renderer exactly once.

use crate::{Frame, Ticket};
use std::sync::{Condvar, Mutex, Weak};

pub(super) struct Picture {
    pub frame: Frame,
    source: Option<Weak<crate::Inbox>>,
}

impl Picture {
    pub fn active(&self) -> bool {
        self.source.as_ref().is_none_or(|source| {
            source
                .upgrade()
                .is_some_and(|s| !s.queue.lock().unwrap().closed)
        })
    }

    pub fn failed(mut self) {
        if let Some(ticket) = self.frame.ticket.take() {
            ticket.failed();
        } else if let Some(source) = self.source.and_then(|s| s.upgrade()) {
            source.presentation_failed(false);
        }
    }
}

#[derive(Default)]
struct State {
    ready: bool,
    closed: bool,
    generation: u64, // Zero means hidden.
    latest: Option<Picture>,
    dirty: bool,
}

#[derive(Default)]
pub(super) struct Inbox {
    state: Mutex<State>,
    wake: Condvar,
}

impl Inbox {
    pub fn ready(&self) {
        self.state.lock().unwrap().ready = true;
    }

    pub fn set_generation(&self, generation: u64) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return false;
        }
        if state.generation != generation {
            state.generation = generation;
            state.dirty = generation != 0 && state.latest.is_some();
            if state.dirty {
                self.wake.notify_one();
            }
        }
        generation != 0
    }

    pub fn submit(&self, frame: Frame) -> Result<(), Frame> {
        let mut state = self.state.lock().unwrap();
        if state.closed || !state.ready || state.generation == 0 {
            // GPUI will show a newer fallback. Never cover it with the old
            // native picture when the layer becomes visible again.
            state.dirty = false;
            let old = state.latest.take();
            drop(state);
            drop(old);
            return Err(frame);
        }
        let old = state.latest.replace(Picture {
            source: frame.ticket.as_deref().map(Ticket::source),
            frame,
        });
        state.dirty = true;
        drop(state);
        self.wake.notify_one();
        drop(old);
        Ok(())
    }

    pub fn recv(&self) -> Option<(u64, Picture)> {
        let mut state = self.state.lock().unwrap();
        while !state.closed {
            if state.dirty {
                state.dirty = false;
                let generation = state.generation;
                let latest = state.latest.as_mut().unwrap();
                let mut frame = latest.frame.preview();
                frame.ticket = latest.frame.ticket.take();
                let source = latest.source.clone();
                return Some((generation, Picture { frame, source }));
            }
            state = self.wake.wait(state).unwrap();
        }
        None
    }

    pub fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        let pending = state.latest.take();
        drop(state);
        self.wake.notify_one();
        drop(pending);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Timing, Video, VideoHeader};
    use std::time::Instant;

    fn frame(red: u8) -> Frame {
        Frame::rgba(1, 1, vec![red, 0, 0, 255])
    }

    #[test]
    fn cached_picture_repaints_only_on_show_or_resize_and_expires_with_the_stream() {
        let video = Video::start(0, false, |_| {}, || {}, |_| {}).unwrap();
        let now = Instant::now();
        let mut first = frame(1);
        first.ticket = Some(Box::new(Ticket::new(
            &video.inbox,
            Timing {
                header: VideoHeader::default(),
                arrived: now,
                captured: None,
                decoding: now,
                decoded: now,
            },
        )));
        let inbox = Inbox::default();
        inbox.ready();
        assert!(inbox.set_generation(1));
        assert!(inbox.submit(first).is_ok());
        let (_, mut initial) = inbox.recv().unwrap();
        initial.frame.ticket.take().unwrap().fallback();
        assert!(inbox.set_generation(1));
        assert!(!inbox.state.lock().unwrap().dirty);
        inbox.set_generation(0);
        assert!(!inbox.state.lock().unwrap().dirty);
        assert!(inbox.set_generation(2));
        let (generation, replay) = inbox.recv().unwrap();
        assert_eq!(generation, 2);
        assert!(replay.active() && replay.frame.ticket.is_none());
        assert_eq!(replay.frame.into_rgba().unwrap()[0], 1);
        assert!(inbox.set_generation(3));
        let (_, resized) = inbox.recv().unwrap();
        assert!(resized.frame.ticket.is_none());
        resized.failed();
        let stats = video.sample();
        assert_eq!((stats.fallback, stats.dropped, stats.errors), (1, 0, 1));
        assert!(inbox.set_generation(4));
        drop(video);
        assert!(!inbox.recv().unwrap().1.active());
        inbox.close();
    }

    #[test]
    fn latest_wins_but_a_newer_hidden_fallback_invalidates_the_cache() {
        let inbox = Inbox::default();
        assert!(inbox.set_generation(1));
        assert!(inbox.submit(frame(1)).is_err());
        inbox.ready();
        assert!(inbox.submit(frame(2)).is_ok());
        assert!(inbox.submit(frame(3)).is_ok());
        assert_eq!(inbox.recv().unwrap().1.frame.into_rgba().unwrap()[0], 3);
        assert!(inbox.submit(frame(4)).is_ok());
        inbox.set_generation(0);
        assert!(inbox.submit(frame(5)).is_err());
        assert!(inbox.set_generation(2));
        assert!(!inbox.state.lock().unwrap().dirty);
        inbox.close();
        assert!(!inbox.set_generation(3));
        assert!(inbox.submit(frame(6)).is_err());
        assert!(inbox.recv().is_none());
    }
}
