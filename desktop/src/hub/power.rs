//! One-shot commands to an already paired host, not desktop sessions.
use super::*;
use airhand_link::Problem;
use airhand_proto::{handshake::DeviceAction, session::DeviceActionStatus};
use std::sync::Weak;

type Reply = Result<DeviceActionStatus, Problem>;

fn actions(device: &Device) -> &'static [DeviceAction] {
    use DeviceAction::*;
    let os = device.os.trim();
    if os.is_empty()
        || os.eq_ignore_ascii_case("unknown")
        || !ConnectionMode::Control.offered(os)
        || !device.valid_target()
        || device
            .host_key
            .as_deref()
            .and_then(airhand_link::secure::unhex32)
            .is_none()
    {
        return &[];
    }
    // Android is the only controllable mobile host. Linux may report an
    // arbitrary distribution name instead of "Linux".
    if os.to_ascii_lowercase().contains("android") {
        &[LockScreen, PowerMenu]
    } else {
        &[LockScreen, Restart, Shutdown]
    }
}

fn title(action: DeviceAction) -> &'static str {
    match action {
        DeviceAction::LockScreen => tr("锁屏", "Lock screen"),
        DeviceAction::Restart => tr("重启", "Restart"),
        DeviceAction::Shutdown => tr("关机", "Shut down"),
        DeviceAction::PowerMenu => tr("电源菜单", "Power menu"),
    }
}

fn question(action: DeviceAction) -> &'static str {
    match action {
        DeviceAction::LockScreen => tr("锁定这台设备的屏幕？", "Lock this device’s screen?"),
        DeviceAction::Restart => tr(
            "重启这台电脑？未保存的工作可能会丢失。",
            "Restart this computer? Unsaved work may be lost.",
        ),
        DeviceAction::Shutdown => tr(
            "关闭这台电脑？未保存的工作可能会丢失。",
            "Shut down this computer? Unsaved work may be lost.",
        ),
        DeviceAction::PowerMenu => tr(
            "在这台设备上显示系统电源菜单？不会直接重启或关机。",
            "Show the system power menu? This won’t restart or shut down the device.",
        ),
    }
}

fn message(reply: &Reply, lan: bool) -> String {
    match reply {
        Ok(DeviceActionStatus::Accepted) => tr("对方已接受请求。", "The device accepted the request."),
        Ok(DeviceActionStatus::Unavailable) => tr(
            "对方不支持此操作，或未开启远程操作权限。",
            "The device doesn’t support this action or remote input is off.",
        ),
        Ok(DeviceActionStatus::Failed) => tr(
            "对方系统未能执行操作，请检查权限和设备状态。",
            "The remote system couldn’t perform the action. Check its permissions and device state.",
        ),
        Err(Problem::HostOffline) => tr("设备离线，未发送请求。", "Device offline. Request not sent."),
        Err(Problem::PairingRequired | Problem::PairingFailed | Problem::PairingUnavailable) => tr(
            "请先连接这台设备，完成配对。",
            "Connect to this device first to complete pairing.",
        ),
        Err(e @ (Problem::HostKeyChanged | Problem::CertMismatch | Problem::NotConnected
            | Problem::HostBusy | Problem::CodeNotFound | Problem::RateLimited
            | Problem::PeerIncompatible { .. } | Problem::Incompatible { .. })) => return session_problem(e, lan),
        // A timeout, dropped connection or unknown reply is not evidence
        // that a destructive action failed. Never display raw error details.
        _ => tr(
            "未收到确认，请检查对方设备的状态。不会自动重试。",
            "No confirmation received. Check the device. Airhand won’t retry.",
        ),
    }
    .into()
}

struct Request {
    device: Device,
    controller: Weak<Controller>,
    action: DeviceAction,
}

impl Request {
    fn matches(&self, device: &Device, controller: &Weak<Controller>) -> bool {
        self.device == *device && self.controller.ptr_eq(controller)
    }
}

enum Stage {
    Confirm,
    Sending,
    Done(Reply),
}

#[derive(Default)]
pub(super) struct Power {
    shown: Option<(Arc<Request>, Stage)>,
    pending: Vec<Arc<Request>>,
}

impl Power {
    pub(super) fn clear(&mut self) {
        // Navigation dismisses the question/result, but cannot revoke an
        // already sent request. Keep blocking duplicates until it settles.
        self.shown = None;
    }

    fn busy(&self, device: &Device) -> bool {
        self.pending.iter().any(|r| r.device.same_target(device))
    }

    fn begin(&mut self, request: &Arc<Request>) -> bool {
        if self.busy(&request.device)
            || !matches!(&self.shown, Some((r, Stage::Confirm)) if Arc::ptr_eq(r, request))
        {
            return false;
        }
        self.shown = Some((request.clone(), Stage::Sending));
        self.pending.push(request.clone());
        true
    }

    fn finish(&mut self, request: &Arc<Request>, reply: Reply) {
        self.pending.retain(|r| !Arc::ptr_eq(r, request));
        if let Some((r, stage)) = &mut self.shown
            && Arc::ptr_eq(r, request)
        {
            *stage = Stage::Done(reply);
        }
    }
}

impl Hub {
    fn power_target(&self, request: &Request, cx: &App) -> Option<Arc<Controller>> {
        let state = self.workspace.read(cx);
        let device = self.selected(cx)?;
        let controller = state.controller_for(&device.server)?;
        (!self.launch_pending(cx)
            && controller.ready()
            && request.matches(device, &Arc::downgrade(controller)))
        .then(|| controller.clone())
    }

    fn send_power(&mut self, request: Arc<Request>, cx: &mut Context<Self>) {
        let Some(controller) = self.power_target(&request, cx) else {
            return;
        };
        if !self.power.begin(&request) {
            return;
        }
        cx.notify();
        let target = request.clone();
        let task = tokio::spawn(async move {
            controller
                .device_action(&target.device, target.action)
                .await
        });
        cx.spawn(async move |this, cx| {
            let reply = task.await.unwrap_or(Err(Problem::HostEnded));
            let _ = this.update(cx, |this, cx| {
                this.power.finish(&request, reply);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn power_panel(&self, device: &Device, cx: &mut Context<Self>) -> Option<Div> {
        let offered = actions(device);
        let state = self.workspace.read(cx);
        if offered.is_empty() {
            return None;
        }
        let controller = state.controller_for(&device.server)?;
        let connected = controller.ready();
        let controller = Arc::downgrade(controller);
        let shown = self
            .power
            .shown
            .as_ref()
            .filter(|(r, _)| r.matches(device, &controller));
        let busy = self.power.busy(device);
        let pending = self.launch_pending(cx);
        let mut buttons = row().flex_wrap();
        for &action in offered {
            let request = Arc::new(Request {
                device: device.clone(),
                controller: controller.clone(),
                action,
            });
            buttons = buttons.child(
                Button::new(title(action))
                    .label(title(action))
                    .disabled(
                        !connected || pending || busy || matches!(shown, Some((_, Stage::Confirm))),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.power_target(&request, cx).is_some()
                            && !this.power.busy(&request.device)
                        {
                            this.power.shown = Some((request.clone(), Stage::Confirm));
                            cx.notify();
                        }
                    })),
            );
        }
        let mut panel = panel_surface().p_4().gap_3().child(
            row()
                .justify_between()
                .flex_wrap()
                .child(section_title("power", tr("设备操作", "Device actions")))
                .child(buttons),
        );
        if busy {
            panel = panel.child(note(tr("正在等待对方确认…", "Waiting for confirmation…")));
        } else if let Some((request, Stage::Confirm)) = shown {
            let request = request.clone();
            let destructive = matches!(
                request.action,
                DeviceAction::Restart | DeviceAction::Shutdown
            );
            panel = panel
                .child(
                    row()
                        .child(div().flex_none().child(code_label(&device.code)))
                        .child(div().truncate().child(device.title()))
                        .child(note(relay_label(self.profile(cx), &device.server)).truncate()),
                )
                .child(question(request.action))
                .child(
                    row()
                        .child(
                            Button::new("cancel-power")
                                .label(tr("取消", "Cancel"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.power.clear();
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("confirm-power")
                                .label(title(request.action))
                                .when(destructive, |b| b.danger())
                                .when(!destructive, |b| b.primary())
                                .disabled(!connected || pending)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.send_power(request.clone(), cx)
                                })),
                        ),
                );
        } else if let Some((request, Stage::Done(reply))) = shown {
            panel = panel.child(note(format!(
                "{} · {}",
                title(request.action),
                message(reply, device.is_lan())
            )));
        } else if !connected {
            panel = panel.child(note(tr(
                "请先连接中转服务器。",
                "Connect to the relay first.",
            )));
        }
        Some(panel)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Arc, Device, DeviceAction, DeviceActionStatus, Power, Problem, Request, Stage, Weak,
        actions,
    };
    use DeviceAction::*;

    // No relay, profile, GPUI window or network runtime in these tests.
    fn device(os: &str) -> Device {
        Device {
            server: "a.invalid:4433".into(),
            code: "123456".into(),
            os: os.into(),
            host_key: Some("ab".repeat(32)),
            ..Default::default()
        }
    }

    fn request(action: DeviceAction) -> Arc<Request> {
        Arc::new(Request {
            device: device("Windows 11"),
            action,
            controller: Weak::new(),
        })
    }

    #[test]
    fn only_paired_hosts_offer_platform_appropriate_actions() {
        for os in ["Windows 11", "macOS 15", "Ubuntu 24.04", "Linux"] {
            assert_eq!(actions(&device(os)), &[LockScreen, Restart, Shutdown]);
        }
        assert_eq!(actions(&device("ANDROID 15")), &[LockScreen, PowerMenu]);
        for os in ["", "unknown", "iPhone", "iOS 17", "iPadOS 18"] {
            assert!(actions(&device(os)).is_empty());
        }
        let mut d = device("Linux");
        for key in [None, Some(String::new()), Some("not a key".into())] {
            d.host_key = key;
            assert!(actions(&d).is_empty());
        }
        let mut local = Device {
            server: airhand_link::lan::NAMESPACE.into(),
            code: "10.0.0.20:4567".into(),
            ..device("Linux")
        };
        assert_eq!(actions(&local), &[LockScreen, Restart, Shutdown]);
        local.resume = Some([1; 16]);
        assert!(actions(&local).is_empty());
        local.resume = None;
        local.host_key = None;
        assert!(actions(&local).is_empty());
    }

    #[test]
    fn confirmation_is_bound_to_the_saved_snapshot() {
        let req = request(Shutdown);
        let saved = &req.device;
        assert!(req.matches(saved, &req.controller));
        for changed in [
            Device {
                server: "b.invalid:4433".into(),
                ..saved.clone()
            },
            Device {
                code: "234567".into(),
                ..saved.clone()
            },
            Device {
                host_key: Some("cd".repeat(32)),
                ..saved.clone()
            },
            Device {
                resume: Some([8; 16]),
                ..saved.clone()
            },
        ] {
            assert!(!req.matches(&changed, &req.controller));
        }
    }

    #[test]
    fn stale_clicks_and_late_replies_cannot_replace_a_new_confirmation() {
        let mut power = Power::default();
        let first = request(Shutdown);
        let second = request(Restart);
        assert!(!power.begin(&first));
        power.shown = Some((first.clone(), Stage::Confirm));
        power.clear();
        assert!(!power.begin(&first));
        power.shown = Some((second.clone(), Stage::Confirm));
        assert!(!power.begin(&first));
        assert!(!power.begin(&request(Restart)));
        assert!(power.begin(&second));
        assert!(!power.begin(&second));
        power.clear();
        assert!(power.busy(&second.device));
        let mut other = request(Shutdown);
        Arc::get_mut(&mut other).unwrap().device.server = "b.invalid:4433".into();
        assert!(!power.busy(&other.device));
        power.shown = Some((other.clone(), Stage::Confirm));
        power.finish(&second, Ok(DeviceActionStatus::Accepted));
        assert!(!power.busy(&second.device));
        assert!(power.begin(&other));
        power.finish(&other, Err(Problem::HostEnded));
        assert!(matches!(
            power.shown,
            Some((_, Stage::Done(Err(Problem::HostEnded))))
        ));
    }
}
