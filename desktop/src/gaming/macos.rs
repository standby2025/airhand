//! AppKit delivers mouse-moved and dragged events on the main thread. A
//! retained local monitor decouples the cursor; no event tap or global hook.
use airhand_proto::session::InputEvent;
use anyhow::{Context, Result, bail, ensure};
use raw_window_handle::{RawWindowHandle, WindowHandle};
use std::ffi::c_void;
use std::ptr::NonNull;

unsafe extern "C" {
    fn ah_mouse_lock(view: *mut c_void, warp: bool, point: *mut i32) -> *mut c_void;
    fn ah_mouse_active(lock: *mut c_void) -> bool;
    fn ah_mouse_read(lock: *mut c_void, delta: *mut i32) -> bool;
    fn ah_mouse_unlock(lock: *mut c_void);
}

pub struct MouseLock {
    monitor: NonNull<c_void>,
    point: [i32; 2],
}

impl MouseLock {
    pub fn new(parent: WindowHandle<'_>, pin: Option<[i32; 2]>) -> Result<Self> {
        let RawWindowHandle::AppKit(view) = parent.as_raw() else {
            bail!("no AppKit view");
        };
        let mut point = pin.unwrap_or_default();
        // Borrow the NSView only for this call. The +1 monitor keeps a weak
        // reference to the window; dropping this non-Send guard releases it.
        let ptr =
            unsafe { ah_mouse_lock(view.ns_view.as_ptr(), pin.is_some(), point.as_mut_ptr()) };
        Ok(Self {
            monitor: NonNull::new(ptr).context("AppKit mouse capture denied")?,
            point,
        })
    }

    pub fn is_active(&self) -> bool {
        unsafe { ah_mouse_active(self.monitor.as_ptr()) }
    }

    pub fn point(&self) -> [i32; 2] {
        self.point
    }

    pub fn poll(&mut self) -> Result<Vec<InputEvent>> {
        let mut delta = [0; 2];
        ensure!(
            unsafe { ah_mouse_read(self.monitor.as_ptr(), delta.as_mut_ptr()) },
            "AppKit released the mouse"
        );
        let [dx, dy] = delta;
        Ok(if dx == 0 && dy == 0 {
            vec![]
        } else {
            vec![InputEvent::MouseDelta { dx, dy }]
        })
    }
}

impl Drop for MouseLock {
    fn drop(&mut self) {
        unsafe { ah_mouse_unlock(self.monitor.as_ptr()) };
    }
}
