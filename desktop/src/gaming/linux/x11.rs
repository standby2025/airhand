//! An independent X client owns the grab, its invisible cursor and an
//! InputOnly confine window. We never consume or replace GPUI's XI2 stream.
use crate::gaming::Motion;
use airhand_proto::session::{InputEvent, MouseButton};
use anyhow::{Result, bail, ensure};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xinput::{
    self, ConnectionExt as _, Device, DeviceClassData, DeviceType, Fp3232, ValuatorMode,
    XIEventMask,
};
use x11rb::protocol::xproto::{
    ChangeWindowAttributesAux, ConnectionExt as _, CreateGCAux, CreateWindowAux, EventMask,
    GrabMode, GrabStatus, MapState, NotifyMode, Rectangle, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::{COPY_FROM_PARENT, CURRENT_TIME, NONE};

pub(super) struct Grab {
    conn: RustConnection,
    window: u32,
    clip: u32,
    sources: Vec<u16>,
    motion: Motion,
    pub(super) active: bool,
}

impl Grab {
    pub(super) fn new(window: u32, pin: Option<[i32; 2]>) -> Result<(Self, [i32; 2])> {
        let (conn, _) = x11rb::connect(None)?;
        let version = conn.xinput_xi_query_version(2, 1)?.reply()?;
        ensure!(
            (version.major_version, version.minor_version) >= (2, 1),
            "XI2.1 raw motion required during a pointer grab"
        );
        let sources = relative_sources(&conn)?;
        let mask = EventMask::FOCUS_CHANGE | EventMask::STRUCTURE_NOTIFY | EventMask::LEAVE_WINDOW;
        conn.change_window_attributes(window, &ChangeWindowAttributesAux::new().event_mask(mask))?
            .check()?;
        ensure!(
            conn.get_input_focus()?.reply()?.focus == window
                && conn.get_window_attributes(window)?.reply()?.map_state == MapState::VIEWABLE,
            "game window not focused"
        );
        let geometry = conn.get_geometry(window)?.reply()?;
        let [x, y] = match pin {
            Some([x, y]) => [i16::try_from(x)?, i16::try_from(y)?],
            None => {
                let p = conn.query_pointer(window)?.reply()?;
                ensure!(p.same_screen, "pointer on another screen");
                [p.win_x, p.win_y]
            }
        };
        ensure!(
            (0..i32::from(geometry.width)).contains(&i32::from(x))
                && (0..i32::from(geometry.height)).contains(&i32::from(y))
                && on_top(&conn, geometry.root, window, x, y)?,
            "game point is off-screen or obscured"
        );
        let cursor = invisible_cursor(&conn, window)?;
        let clip = conn.generate_id()?;
        conn.create_window(
            0,
            clip,
            window,
            x,
            y,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            COPY_FROM_PARENT,
            &CreateWindowAux::new(),
        )?
        .check()?;
        conn.map_window(clip)?.check()?;
        // The private client receives clicks and wheel while grabbed.
        // Keyboard focus and shortcuts, including Esc, stay with GPUI.
        let grab = conn
            .grab_pointer(
                false,
                window,
                EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                clip,
                cursor,
                CURRENT_TIME,
            )?
            .reply()?;
        ensure!(
            grab.status == GrabStatus::SUCCESS,
            "X11 pointer grab denied"
        );
        let pointer = conn.query_pointer(window)?.reply()?;
        ensure!(
            pointer.same_screen
                && pointer.child == clip
                && [pointer.win_x, pointer.win_y] == [x, y]
                && conn.get_input_focus()?.reply()?.focus == window,
            "X11 did not confine the game pointer"
        );
        // Subscribe only AFTER a successful foreground grab. The private
        // connection (and thus every selection) dies with this guard.
        conn.xinput_xi_select_events(
            geometry.root,
            &[
                xinput::EventMask {
                    deviceid: Device::ALL_MASTER.into(),
                    mask: vec![XIEventMask::RAW_MOTION],
                },
                xinput::EventMask {
                    deviceid: Device::ALL.into(),
                    mask: vec![XIEventMask::HIERARCHY],
                },
            ],
        )?
        .check()?;
        let capture = Self {
            conn,
            window,
            clip,
            sources,
            motion: Motion::default(),
            active: true,
        };
        Ok((capture, [i32::from(x), i32::from(y)]))
    }

    pub(super) fn poll(&mut self) -> Result<Vec<InputEvent>> {
        let mut events = Vec::new();
        // Don't let a fast device monopolize the foreground loop.
        for _ in 0..256 {
            let Some(event) = self.conn.poll_for_event()? else {
                break;
            };
            match event {
                Event::XinputRawMotion(e)
                    if e.response_type & 0x80 == 0 && self.sources.contains(&e.sourceid) =>
                {
                    let (x, y) = raw_axes(&e.valuator_mask, &e.axisvalues_raw);
                    self.motion.add(x, y);
                }
                Event::ButtonPress(e) | Event::ButtonRelease(e) if e.response_type & 0x80 == 0 => {
                    events.extend(self.motion.take());
                    let down = e.response_type == x11rb::protocol::xproto::BUTTON_PRESS_EVENT;
                    events.extend(button(e.detail, down));
                }
                Event::XinputHierarchy(_) => self.sources = relative_sources(&self.conn)?,
                Event::LeaveNotify(e) if e.mode != NotifyMode::UNGRAB => {}
                Event::FocusOut(_)
                | Event::LeaveNotify(_)
                | Event::DestroyNotify(_)
                | Event::UnmapNotify(_)
                | Event::Error(_) => {
                    self.active = false;
                    bail!("lost X11 mouse grab");
                }
                _ => {}
            }
        }
        events.extend(self.motion.take());
        if !events.is_empty() {
            let focus = self.conn.get_input_focus()?;
            let pointer = self.conn.query_pointer(self.window)?;
            ensure!(
                focus.reply()?.focus == self.window && pointer.reply()?.child == self.clip,
                "lost X11 focus or confinement"
            );
        }
        Ok(events)
    }
}

impl Drop for Grab {
    fn drop(&mut self) {
        let _ = self.conn.ungrab_pointer(CURRENT_TIME);
        let _ = self.conn.flush();
    }
}

// Walk the server's stacking order, including a window manager's frame.
fn on_top(conn: &RustConnection, root: u32, window: u32, x: i16, y: i16) -> Result<bool> {
    let absolute = conn.translate_coordinates(window, root, x, y)?.reply()?;
    let mut current = root;
    for _ in 0..32 {
        let below = conn
            .translate_coordinates(root, current, absolute.dst_x, absolute.dst_y)?
            .reply()?;
        if !below.same_screen || below.child == NONE {
            break;
        }
        if below.child == window {
            return Ok(true);
        }
        current = below.child;
    }
    Ok(false)
}

fn invisible_cursor(conn: &RustConnection, window: u32) -> Result<u32> {
    let mask = conn.generate_id()?;
    let gc = conn.generate_id()?;
    let cursor = conn.generate_id()?;
    conn.create_pixmap(1, mask, window, 1, 1)?.check()?;
    conn.create_gc(gc, mask, &CreateGCAux::new().foreground(0))?
        .check()?;
    conn.poly_fill_rectangle(
        mask,
        gc,
        &[Rectangle {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        }],
    )?
    .check()?;
    conn.create_cursor(cursor, mask, mask, 0, 0, 0, 0, 0, 0, 0, 0)?
        .check()?;
    Ok(cursor)
}

fn relative_sources(conn: &RustConnection) -> Result<Vec<u16>> {
    let devices = conn.xinput_xi_query_device(Device::ALL)?.reply()?.infos;
    // XI2 root selections can span multiple seats. Never capture a second
    // user's pointer or interpret a touchscreen's absolute axes as deltas.
    let mut masters = devices
        .iter()
        .filter(|d| d.type_ == DeviceType::MASTER_POINTER);
    let Some(master) = masters.next() else {
        bail!("no X11 pointer");
    };
    ensure!(masters.next().is_none(), "ambiguous X11 pointer seat");
    let sources: Vec<_> = devices
        .iter()
        .filter(|d| {
            d.enabled && d.type_ == DeviceType::SLAVE_POINTER && d.attachment == master.deviceid
        })
        .filter(|d| {
            [0, 1].into_iter().all(|axis| {
                d.classes.iter().any(|c| {
                    matches!(&c.data, DeviceClassData::Valuator(v)
                        if v.number == axis && v.mode == ValuatorMode::RELATIVE)
                })
            })
        })
        .map(|d| d.deviceid)
        .collect();
    ensure!(!sources.is_empty(), "no relative X11 pointer");
    Ok(sources)
}

fn raw_axes(mask: &[u32], values: &[Fp3232]) -> (f64, f64) {
    // Values are packed in mask order and XI2 can omit either axis.
    let bits = mask.first().copied().unwrap_or_default();
    let mut values = values.iter();
    let mut axis = |bit| {
        if bits & bit == 0 {
            return 0.;
        }
        values.next().map_or(0., |v| {
            f64::from(v.integral) + f64::from(v.frac) / 4_294_967_296.
        })
    };
    (axis(1), axis(2))
}

fn button(code: u8, down: bool) -> Option<InputEvent> {
    let button = match code {
        1 => MouseButton::Left,
        2 => MouseButton::Middle,
        3 => MouseButton::Right,
        8 => MouseButton::Back,
        9 => MouseButton::Forward,
        4..=7 if down => {
            let (dx, dy) = [(0, 120), (0, -120), (-120, 0), (120, 0)][usize::from(code - 4)];
            return Some(InputEvent::Wheel { dx, dy });
        }
        _ => return None,
    };
    Some(InputEvent::MouseButton { button, down })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_raw_valuators_skip_scroll_and_preserve_signed_fractions() {
        let values = [Fp3232 {
            integral: -2,
            frac: 1 << 31,
        }];
        assert_eq!(raw_axes(&[2], &values), (0., -1.5));
        assert_eq!(raw_axes(&[1], &values), (-1.5, 0.));
        assert_eq!(raw_axes(&[4], &values), (0., 0.));
    }

    #[test]
    fn a_grab_can_finish_a_drag_started_before_it_was_created() {
        let mut held = crate::input::MouseButtons::default();
        held.edge(gpui_kit::MouseButton::Right, true).unwrap();
        assert!(held.accept(&button(4, true).unwrap()));
        assert!(button(4, false).is_none());
        assert!(!held.is_empty());
        assert!(held.accept(&button(3, false).unwrap()));
        assert!(held.is_empty());
    }
}
