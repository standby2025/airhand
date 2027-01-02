//! Windows and macOS: GPUI already pumps the native event loop.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use anyhow::Result;
use async_channel::Sender;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, MenuItemKind, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use super::{Event, Icons, Model, Row, Row::*};

pub(super) struct Backend {
    tray: TrayIcon,
    callbacks: Rc<Callbacks>,
    icons: Icons<Icon>,
    online: bool,
    tooltip: String,
}

type Entries = Vec<(MenuItemKind, Row)>;

struct Callbacks {
    tx: Sender<Event>,
    entries: RefCell<Entries>,
}

// Both libraries take process-wide, write-once handlers but deliver events
// on the creating thread. Do not let either handler keep a closed tray alive.
thread_local! {
    static ACTIVE: RefCell<Weak<Callbacks>> = const { RefCell::new(Weak::new()) };
}

fn menu_event(event: MenuEvent) {
    let Some(active) = ACTIVE.with_borrow(Weak::upgrade) else {
        return;
    };
    let Ok(entries) = active.entries.try_borrow() else {
        return; // a nested event from a menu being replaced
    };
    if let Some((_, row)) = entries.iter().find(|(item, _)| item.id() == event.id())
        && let Some(event) = row.event()
    {
        let _ = active.tx.try_send(event);
    }
}

fn tray_event(event: TrayIconEvent) {
    if cfg!(windows)
        && let TrayIconEvent::Click {
            id,
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        && id.as_ref() == "airhand"
        && let Some(active) = ACTIVE.with_borrow(Weak::upgrade)
    {
        let _ = active.tx.try_send(Event::Open);
    }
}

fn build_menu(rows: Vec<Row>) -> Result<(Menu, Entries)> {
    let menu = Menu::new();
    for row in &rows {
        match row {
            Separator => menu.append(&PredefinedMenuItem::separator())?,
            Label(text) | Button(text, _) => menu.append(&MenuItem::new(
                text.replace('&', "&&"),
                matches!(row, Button(..)),
                None,
            ))?,
            Check(text, checked, action) => menu.append(&CheckMenuItem::new(
                text.replace('&', "&&"),
                action.is_some(),
                *checked,
                None,
            ))?,
        }
    }
    let entries = menu.items().into_iter().zip(rows).collect();
    Ok((menu, entries))
}

impl Backend {
    pub(super) fn new(tx: Sender<Event>, model: Model) -> Result<Self> {
        let icons = Icons::load(|rgba| {
            let (w, h) = rgba.dimensions();
            Ok(Icon::from_rgba(rgba.into_raw(), w, h)?)
        })?;
        let (menu, entries) = build_menu(model.rows)?;
        MenuEvent::set_event_handler(Some(menu_event));
        TrayIconEvent::set_event_handler(Some(tray_event));
        let tray = TrayIconBuilder::new()
            .with_id("airhand")
            .with_icon(icons.get(model.online))
            .with_tooltip(format!("Airhand · {}", model.tooltip))
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(cfg!(target_os = "macos"))
            .build()?;
        let callbacks = Rc::new(Callbacks {
            tx,
            entries: RefCell::new(entries),
        });
        ACTIVE.set(Rc::downgrade(&callbacks));
        Ok(Self {
            tray,
            callbacks,
            icons,
            online: model.online,
            tooltip: model.tooltip,
        })
    }

    pub(super) fn refresh(&mut self, model: Model) {
        if let Err(error) = self.refresh_menu(model.rows) {
            tracing::warn!(%error, "cannot refresh tray menu");
            let _ = self.callbacks.tx.try_send(Event::Unavailable);
        }
        if self.online != model.online {
            match self.tray.set_icon(Some(self.icons.get(model.online))) {
                Ok(()) => self.online = model.online,
                Err(error) => tracing::warn!(%error, "cannot refresh tray icon"),
            }
        }
        if self.tooltip != model.tooltip {
            let tip = format!("Airhand · {}", model.tooltip);
            match self.tray.set_tooltip(Some(tip)) {
                Ok(()) => self.tooltip = model.tooltip,
                Err(error) => tracing::warn!(%error, "cannot refresh tray tooltip"),
            }
        }
    }

    fn refresh_menu(&self, rows: Vec<Row>) -> Result<()> {
        // Keep native IDs stable during frequent progress/status updates.
        // Use new IDs when commands change so a late click cannot be retargeted.
        let mut entries = self.callbacks.entries.borrow_mut();
        let reuse = entries.len() == rows.len()
            && entries
                .iter()
                .zip(&rows)
                .all(|((_, old), new)| match (old, new) {
                    (Separator, Separator) | (Label(_), Label(_)) => true,
                    (Button(a, _), Button(b, _)) => a == b && old.target() == new.target(),
                    (Check(a, ..), Check(b, ..)) => a == b,
                    _ => false,
                });
        if !reuse {
            let (menu, new) = build_menu(rows)?;
            self.tray.set_menu(Some(Box::new(menu)));
            *entries = new;
            return Ok(());
        }
        for ((item, old), row) in entries.iter_mut().zip(rows) {
            match (item, &*old, &row) {
                (MenuItemKind::MenuItem(item), Label(a), Label(b)) if a != b => {
                    item.set_text(b.replace('&', "&&"));
                }
                (MenuItemKind::Check(item), _, Check(_, checked, action)) => {
                    // Muda toggles on click; always restore the actual state,
                    // including after a cancelled prompt or a failed save.
                    item.set_checked(*checked);
                    item.set_enabled(action.is_some());
                }
                _ => {}
            }
            *old = row;
        }
        Ok(())
    }
}
