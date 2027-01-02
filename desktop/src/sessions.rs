//! The hub may be closed while sessions keep running. Keep weak references
//! at app scope, and reserve the target *before* waiting on GPUI to open it.
use crate::{launch::ConnectionMode, remote::Remote};
use airhand_profile::Device;
use gpui_kit::{AnyWindowHandle, App, Entity, Global, WeakEntity};
use std::rc::Rc;

#[derive(PartialEq, Eq)]
struct Target {
    server: String,
    code: String,
    host_key: Option<String>,
    mode: ConnectionMode,
}

impl Target {
    fn matches(&self, d: &Device, mode: ConnectionMode, pending: bool) -> bool {
        !matches!(mode, ConnectionMode::Application | ConnectionMode::Terminal)
            // Only a pending window has no live mode yet. An established
            // desktop may have switched between viewing and controlling.
            && (!pending || (self.mode == mode && self.host_key == d.host_key))
            && d.matches_target(&self.server, &self.code)
    }
}

struct Entry {
    target: Rc<Target>,
    window: Option<(AnyWindowHandle, WeakEntity<Remote>)>,
}

#[derive(Default)]
struct Sessions(Vec<Entry>);
impl Global for Sessions {}

pub(super) fn init(cx: &mut App) {
    cx.set_global(Sessions::default());
    cx.on_window_closed(|cx, id| {
        cx.global_mut::<Sessions>().0.retain(|entry| {
            entry
                .window
                .as_ref()
                .is_none_or(|(handle, _)| handle.window_id() != id)
        });
    })
    .detach();
}

pub(super) struct Ticket(Rc<Target>);

pub(super) fn open(device: &Device, mode: ConnectionMode, cx: &mut App) -> Option<Ticket> {
    let mut found = None;
    for entry in &cx.global::<Sessions>().0 {
        if !entry.target.matches(device, mode, entry.window.is_none()) {
            continue;
        }
        // Pending: ignore a second click rather than race a second handshake.
        let (handle, weak) = entry.window.as_ref()?;
        if let Some(view) = weak.upgrade()
            && view.read(cx).reusable(device, mode)
        {
            found = Some(*handle);
            break;
        }
    }
    if let Some(handle) = found
        && handle
            .update(cx, |_, w, cx| {
                cx.activate(true);
                w.activate_window();
            })
            .is_ok()
    {
        return None;
    }
    let target = Rc::new(Target {
        server: device.server.clone(),
        code: device.code.clone(),
        host_key: device.host_key.clone(),
        mode,
    });
    cx.global_mut::<Sessions>().0.push(Entry {
        target: target.clone(),
        window: None,
    });
    Some(Ticket(target))
}

impl Ticket {
    pub(super) fn finish(self, opened: Option<&(AnyWindowHandle, Entity<Remote>)>, cx: &mut App) {
        cx.global_mut::<Sessions>().0.retain_mut(|entry| {
            if !Rc::ptr_eq(&entry.target, &self.0) {
                return true;
            }
            entry.window = opened.map(|(handle, view)| (*handle, view.downgrade()));
            entry.window.is_some()
        });
    }
}

#[test]
fn sessions_do_not_cross_role_or_relay_boundaries() {
    let mut device = Device {
        server: "a:4433".into(),
        code: "123456".into(),
        ..Default::default()
    };
    let mut t = Target {
        server: device.server.clone(),
        code: device.code.clone(),
        host_key: None,
        mode: ConnectionMode::Control,
    };
    assert!(t.matches(&device, ConnectionMode::Control, true));
    assert!(!t.matches(&device, ConnectionMode::Watch, true));
    assert!(t.matches(&device, ConnectionMode::Watch, false));
    device.host_key = Some("ab".repeat(32));
    assert!(!t.matches(&device, ConnectionMode::Control, true));
    t.host_key.clone_from(&device.host_key);
    assert!(t.matches(&device, ConnectionMode::Control, true));
    t.mode = ConnectionMode::Watch;
    assert!(t.matches(&device, ConnectionMode::Control, false));
    assert!(!t.matches(&device, ConnectionMode::Control, true));
    for mode in [ConnectionMode::Application, ConnectionMode::Terminal] {
        t.mode = mode;
        assert!(!t.matches(&device, mode, true));
        assert!(!t.matches(&device, mode, false));
    }
    t.mode = ConnectionMode::Extend;
    device.server = "b:4433".into();
    assert!(!t.matches(&device, ConnectionMode::Extend, false));
}
