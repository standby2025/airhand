//! SDL2 supplies the controller mapping database and hotplug/force-feedback
//! drivers. Use only its joystick subsystem, never SDL video or a global pump.
use super::{Pad, SLOTS, Sample};
use airhand_proto::session::gamepad_buttons as button;
use anyhow::{Result, ensure};
use raw_window_handle::WindowHandle;
use std::ffi::{CStr, c_int, c_void};
use std::ptr::NonNull;
use std::time::{Duration, Instant};

const GAMECONTROLLER: u32 = 0x2000;

#[link(name = "SDL2")]
unsafe extern "C" {
    fn SDL_WasInit(flags: u32) -> u32;
    fn SDL_InitSubSystem(flags: u32) -> c_int;
    fn SDL_QuitSubSystem(flags: u32);
    fn SDL_GetError() -> *const std::ffi::c_char;
    fn SDL_GameControllerEventState(state: c_int) -> c_int;
    fn SDL_JoystickEventState(state: c_int) -> c_int;
    fn SDL_GameControllerUpdate();
    fn SDL_NumJoysticks() -> c_int;
    fn SDL_IsGameController(index: c_int) -> c_int;
    fn SDL_JoystickGetDeviceInstanceID(index: c_int) -> i32;
    fn SDL_GameControllerOpen(index: c_int) -> *mut c_void;
    fn SDL_GameControllerClose(pad: *mut c_void);
    fn SDL_GameControllerGetAttached(pad: *mut c_void) -> c_int;
    fn SDL_GameControllerGetButton(pad: *mut c_void, button: c_int) -> u8;
    fn SDL_GameControllerGetAxis(pad: *mut c_void, axis: c_int) -> i16;
    fn SDL_GameControllerRumble(pad: *mut c_void, low: u16, high: u16, ms: u32) -> c_int;
}

struct Controller {
    id: i32,
    handle: NonNull<c_void>,
    vibrating: bool,
}

impl Controller {
    fn read(&self) -> Pad {
        // SDL_GameControllerButton order (physical positions, not labels).
        const BUTTONS: [u16; 15] = [
            button::A,
            button::B,
            button::X,
            button::Y,
            button::BACK,
            button::GUIDE,
            button::START,
            button::LEFT_THUMB,
            button::RIGHT_THUMB,
            button::LEFT_SHOULDER,
            button::RIGHT_SHOULDER,
            button::DPAD_UP,
            button::DPAD_DOWN,
            button::DPAD_LEFT,
            button::DPAD_RIGHT,
        ];
        let pad = self.handle.as_ptr();
        let mut buttons = 0;
        for (index, bit) in BUTTONS.into_iter().enumerate() {
            if unsafe { SDL_GameControllerGetButton(pad, index as c_int) } != 0 {
                buttons |= bit;
            }
        }
        let axis = |i| unsafe { SDL_GameControllerGetAxis(pad, i) };
        Pad {
            buttons,
            left_trigger: trigger(axis(4)),
            right_trigger: trigger(axis(5)),
            left_x: axis(0),
            left_y: axis(1).saturating_neg(),
            right_x: axis(2),
            right_y: axis(3).saturating_neg(),
        }
    }

    fn rumble(&mut self, [large, small]: [u8; 2]) {
        let low = u16::from(large) * 257;
        let high = u16::from(small) * 257;
        self.vibrating = (low | high) != 0;
        // Unsupported devices can still forward input.
        unsafe { SDL_GameControllerRumble(self.handle.as_ptr(), low, high, 1000) };
    }
}

fn trigger(value: i16) -> u8 {
    ((i32::from(value.max(0)) * 255 + 16383) / 32767) as u8
}

impl Drop for Controller {
    fn drop(&mut self) {
        if self.vibrating {
            self.rumble([0, 0]);
        }
        unsafe { SDL_GameControllerClose(self.handle.as_ptr()) };
    }
}

pub(super) struct Devices {
    slots: [Option<Controller>; SLOTS],
    next_scan: Instant,
}

impl Devices {
    pub(super) fn open(_: WindowHandle<'_>) -> Result<Self> {
        // Event state is process-wide. Don't disturb another SDL user.
        ensure!(unsafe { SDL_WasInit(0) } == 0, "SDL already in use");
        unsafe {
            ensure!(
                SDL_InitSubSystem(GAMECONTROLLER) == 0,
                "SDL game controller: {:?}",
                CStr::from_ptr(SDL_GetError())
            );
            SDL_GameControllerEventState(0);
            SDL_JoystickEventState(0);
        }
        Ok(Self {
            slots: Default::default(),
            next_scan: Instant::now(),
        })
    }

    pub(super) fn sample(&mut self) -> Result<Sample> {
        unsafe { SDL_GameControllerUpdate() };
        let now = Instant::now();
        if now >= self.next_scan {
            self.next_scan = now + Duration::from_millis(500);
            // Use instance IDs, not enumeration indices. Scan BEFORE freeing
            // detached slots: a replacement must follow a removal snapshot.
            let n = unsafe { SDL_NumJoysticks() };
            ensure!(n >= 0, "cannot enumerate game controllers");
            for i in 0..n {
                let Some(slot) = self.slots.iter().position(Option::is_none) else {
                    break;
                };
                let id = unsafe { SDL_JoystickGetDeviceInstanceID(i) };
                if id >= 0
                    && !self.slots.iter().flatten().any(|c| c.id == id)
                    && unsafe { SDL_IsGameController(i) } != 0
                    && let Some(handle) = NonNull::new(unsafe { SDL_GameControllerOpen(i) })
                {
                    self.slots[slot] = Some(Controller {
                        id,
                        handle,
                        vibrating: false,
                    });
                }
            }
        }
        Ok(std::array::from_fn(|i| {
            let c = self.slots[i].as_ref()?;
            if unsafe { SDL_GameControllerGetAttached(c.handle.as_ptr()) } == 0 {
                self.slots[i] = None;
                return None;
            }
            Some(c.read())
        }))
    }

    pub(super) fn rumble(&mut self, i: usize, levels: [u8; 2]) {
        if let Some(c) = &mut self.slots[i] {
            c.rumble(levels);
        }
    }
}

impl Drop for Devices {
    fn drop(&mut self) {
        self.slots = Default::default();
        unsafe { SDL_QuitSubSystem(GAMECONTROLLER) };
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn zero_based_sdl_triggers_use_the_full_wire_range() {
        assert_eq!([-1, 0, 16384, 32767].map(super::trigger), [0, 0, 128, 255]);
    }
}
