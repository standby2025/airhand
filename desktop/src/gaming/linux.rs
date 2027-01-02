//! Select by the actual GPUI handles. A Wayland session can have DISPLAY
//! set as well, but an XWayland grab cannot lock a native Wayland surface.
use airhand_proto::session::InputEvent;
use anyhow::{Result, bail};
use raw_window_handle::{DisplayHandle, RawDisplayHandle, RawWindowHandle, WindowHandle};

#[path = "linux/wayland.rs"]
mod wl;
#[path = "linux/x11.rs"]
mod x11;
pub use wl::Display;

pub fn wayland(window: &WindowHandle<'_>) -> bool {
    matches!(window.as_raw(), RawWindowHandle::Wayland(_))
}

enum Capture {
    X11(Box<x11::Grab>),
    Wayland(Box<wl::Lock>),
}

pub struct MouseLock {
    capture: Capture,
    point: [i32; 2],
}

impl MouseLock {
    pub fn new(
        window: WindowHandle<'_>,
        display: DisplayHandle<'_>,
        context: &mut Display,
        pin: Option<[i32; 2]>,
        scale: f32,
    ) -> Result<Self> {
        let window = match (window.as_raw(), display.as_raw()) {
            (RawWindowHandle::Wayland(w), RawDisplayHandle::Wayland(d)) => {
                let (lock, point) = context.lock(w, d, scale)?;
                return Ok(Self {
                    capture: Capture::Wayland(Box::new(lock)),
                    point,
                });
            }
            (RawWindowHandle::Xcb(x), RawDisplayHandle::Xcb(_)) => x.window.get(),
            (RawWindowHandle::Xlib(x), RawDisplayHandle::Xlib(_)) => u32::try_from(x.window)?,
            _ => bail!("unsupported game window"),
        };
        let (grab, point) = x11::Grab::new(window, pin)?;
        Ok(Self {
            capture: Capture::X11(Box::new(grab)),
            point,
        })
    }

    pub fn point(&self) -> [i32; 2] {
        self.point
    }

    pub fn is_active(&self) -> bool {
        match &self.capture {
            Capture::X11(grab) => grab.active,
            Capture::Wayland(lock) => lock.active(),
        }
    }

    pub fn poll(&mut self) -> Result<Vec<InputEvent>> {
        match &mut self.capture {
            Capture::X11(grab) => grab.poll(),
            Capture::Wayland(lock) => lock.poll(),
        }
    }
}
