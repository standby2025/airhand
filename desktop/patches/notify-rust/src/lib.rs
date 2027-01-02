//! The narrow notification interface used by gpui_platform_linux. GPUI
//! calls show/wait on a worker, not the UI or the portal host's main context.
#![cfg(target_os = "linux")]

use anyhow::{Context, Result};
use gio::{DBusCallFlags, DBusConnection, DBusSignalFlags, SignalSubscriptionId};
use glib::{MainContext, Variant, prelude::*};
use std::{collections::HashMap, time::Duration};
use tokio::sync::mpsc;

const BUS: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

#[derive(Default, Clone)]
pub struct Notification {
    name: String,
    title: String,
    text: String,
    actions: Vec<String>,
}

impl Notification {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn appname(&mut self, name: &str) -> &mut Self {
        name.clone_into(&mut self.name);
        self
    }
    pub fn summary(&mut self, title: &str) -> &mut Self {
        title.clone_into(&mut self.title);
        self
    }
    pub fn body(&mut self, text: &str) -> &mut Self {
        text.clone_into(&mut self.text);
        self
    }
    pub fn action(&mut self, key: &str, label: &str) -> &mut Self {
        self.actions.extend([key.to_owned(), label.to_owned()]);
        self
    }
    pub fn finalize(&self) -> Self {
        self.clone()
    }

    pub fn show(&self) -> Result<NotificationHandle> {
        let context = MainContext::new();
        context.with_thread_default(|| {
            let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
            let (send, recv) = mpsc::channel(8);
            // Subscribe *before* Notify and process signals on this private
            // context only after the returned ID is available.
            let id = std::rc::Rc::new(std::cell::Cell::new(0u32));
            let expected = id.clone();
            let subscription = bus.signal_subscribe(
                Some(BUS),
                Some(BUS),
                None,
                Some(PATH),
                None,
                DBusSignalFlags::NONE,
                move |_, _, _, _, member, args| {
                    let reply = match member {
                        "ActionInvoked" => args.get::<(u32, String)>(),
                        "NotificationClosed" => args
                            .get::<(u32, u32)>()
                            .map(|(n, _)| (n, "__closed".into())),
                        _ => None,
                    };
                    if let Some((n, action)) = reply
                        && n == expected.get()
                    {
                        let _ = send.try_send(action);
                    }
                },
            );
            let handle = NotificationHandle {
                context: context.clone(),
                bus,
                subscription: Some(subscription),
                recv,
            };
            let params = (
                &self.name,
                0u32,
                "",
                &self.title,
                glib::markup_escape_text(&self.text).as_str(),
                &self.actions,
                HashMap::<String, Variant>::new(),
                -1i32,
            )
                .to_variant();
            let reply = handle.bus.call_sync(
                Some(BUS),
                PATH,
                BUS,
                "Notify",
                Some(&params),
                None,
                DBusCallFlags::NONE,
                3000,
                gio::Cancellable::NONE,
            )?;
            id.set(reply.get::<(u32,)>().context("invalid notification id")?.0);
            Ok(handle)
        })?
    }
}

pub struct NotificationHandle {
    context: MainContext,
    bus: DBusConnection,
    subscription: Option<SignalSubscriptionId>,
    recv: mpsc::Receiver<String>,
}

impl NotificationHandle {
    pub fn wait_for_action(mut self, callback: impl FnOnce(&str)) {
        let response = self.context.block_on(async {
            tokio::select! {
                value = self.recv.recv() => value,
                // The notification daemon can exit without closing the item.
                _ = glib::timeout_future(Duration::from_secs(120)) => None,
            }
        });
        callback(response.as_deref().unwrap_or("__closed"));
    }
}

impl Drop for NotificationHandle {
    fn drop(&mut self) {
        if let Some(id) = self.subscription.take() {
            self.bus.signal_unsubscribe(id);
        }
    }
}
