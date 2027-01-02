//! Host reports have independent lifetimes. A recovered capture must not
//! dismiss a permission warning, audio failure or unrelated local error.
use super::*;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Issue {
    Permissions,
    Wayland,
    NoDisplays,
    Capture,
    Audio,
    Awdl,
    WindowsToGo,
}

#[derive(Default)]
pub(super) struct HostNotices(BTreeMap<Issue, NoticeView>);

impl HostNotices {
    pub(super) fn update(&mut self, mut notice: NoticeView) {
        use NoticeView::*;
        let (issue, active) = match &notice {
            MissingPermissions { screen, input } => (Issue::Permissions, *screen || *input),
            Wayland => (Issue::Wayland, true),
            NoDisplays => (Issue::NoDisplays, true),
            CaptureFailed { .. } => (Issue::Capture, true),
            CaptureRecovered => (Issue::Capture, false),
            AudioFailed { .. } => (Issue::Audio, true),
            AudioRecovered => (Issue::Audio, false),
            Awdl { active } => (Issue::Awdl, *active),
            WindowsToGo => (Issue::WindowsToGo, true),
        };
        if active {
            if let CaptureFailed { detail } | AudioFailed { detail } = &mut notice {
                // The peer supplies this diagnostic. Keep the banner one line.
                *detail = detail
                    .chars()
                    .take(240)
                    .filter(|c| {
                        !c.is_control()
                            && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                    })
                    .collect();
            }
            self.0.insert(issue, notice);
        } else {
            self.0.remove(&issue);
        }
    }

    pub(super) fn displays_available(&mut self) {
        self.0.remove(&Issue::NoDisplays);
    }

    fn visible(&self, watch: bool) -> Option<(Issue, &NoticeView)> {
        self.0.iter().find_map(|(&issue, notice)| {
            let irrelevant =
                watch && matches!(notice, NoticeView::MissingPermissions { screen: false, .. });
            (!irrelevant).then_some((issue, notice))
        })
    }

    fn dismiss(&mut self, issue: Issue, expected: &NoticeView) {
        if self.0.get(&issue) == Some(expected) {
            self.0.remove(&issue);
        }
    }
}

fn permissions(platform: Option<Platform>, screen: bool, input: bool) -> &'static str {
    match platform {
        Some(Platform::Android) if !screen => tr(
            "请在对方手机的 Airhand → 共享屏幕中打开「远程操作」无障碍服务。",
            "On the phone, enable Remote control in Airhand → Share screen (Accessibility).",
        ),
        Some(Platform::Linux) if screen => tr(
            "请在对方电脑上选择屏幕，并在系统对话框中允许共享。",
            "On the remote computer, select a screen and approve sharing in the system dialog.",
        ),
        Some(Platform::Linux) => tr(
            "键鼠控制受限，请检查对方的 Wayland 共享模式和输入权限。",
            "Input is limited. Check Wayland sharing mode and input permissions on the host.",
        ),
        Some(Platform::Mac) if screen && input => tr(
            "请在对方 Mac 的「隐私与安全性」允许屏幕录制和辅助功能，然后重新打开 Airhand。",
            "On the Mac, allow Screen Recording and Accessibility in Privacy & Security. Reopen Airhand.",
        ),
        Some(Platform::Mac) if screen => tr(
            "请在对方 Mac 的「隐私与安全性」允许屏幕与系统录音，然后重新打开 Airhand。",
            "On the Mac, allow Screen & System Audio Recording in Privacy & Security. Reopen Airhand.",
        ),
        Some(Platform::Mac) => tr(
            "请在对方 Mac 的「系统设置 → 隐私与安全性 → 辅助功能」允许 Airhand 控制键鼠。",
            "On the Mac, allow Airhand in System Settings → Privacy & Security → Accessibility.",
        ),
        _ if screen => tr(
            "请在对方设备上允许录制屏幕。",
            "Allow screen recording on the remote device.",
        ),
        _ => tr(
            "请在对方设备上允许远程操作。",
            "Allow remote input on the remote device.",
        ),
    }
}

fn message(notice: &NoticeView, platform: Option<Platform>, watch: bool) -> String {
    use NoticeView::*;
    match notice {
        MissingPermissions { screen, input } => permissions(platform, *screen, *input && !watch),
        NoDisplays if platform == Some(Platform::Windows) => tr(
            "对方没有可用显示器。请连接显示器，或在对方电脑的「设置 → 组件」检查 VDD。",
            "No remote display. Connect a monitor or check VDD under Settings → Components on the remote PC.",
        ),
        NoDisplays => tr("对方没有可用显示器。", "No remote displays are available."),
        Wayland => tr(
            "对方 Wayland 共享失败。请检查共享模式、桌面环境和 PipeWire，再重新连接。",
            "Wayland sharing failed. Check the host’s sharing mode, compositor and PipeWire, then reconnect.",
        ),
        CaptureFailed { detail } => return format!("{} {detail}", tr(
            "对方采集画面失败，正在重试。", "Remote capture failed. Retrying.",
        )),
        AudioFailed { detail } => return format!("{} {detail}", tr(
            "对方无法采集声音，正在重试。", "The host cannot capture audio. Retrying.",
        )),
        Awdl { .. } => tr(
            "对方 Mac 的隔空投送可能导致卡顿，请改用网线或在对方暂停隔空投送。",
            "AirDrop may cause stuttering. Use Ethernet or pause AirDrop on the remote Mac.",
        ),
        WindowsToGo => tr(
            "对方为 Windows To Go，系统限制硬件编码，画面可能卡顿。",
            "The host reports Windows To Go. Software encoding may reduce frame rate.",
        ),
        CaptureRecovered | AudioRecovered => return String::new(),
    }.into()
}

impl Remote {
    pub(super) fn has_notice(&self) -> bool {
        self.notice.is_some() || self.host_notices.visible(self.view_only).is_some()
    }

    pub(super) fn notice_row(&self, cx: &mut Context<Self>) -> Div {
        let sid = self.sid();
        let host = self
            .host_notices
            .visible(self.view_only)
            .map(|(k, n)| (k, n.clone()));
        let local = self.notice.clone();
        let text = local
            .clone()
            .or_else(|| {
                host.as_ref()
                    .map(|(_, n)| message(n, self.platform, self.view_only))
            })
            .unwrap_or_default();
        row()
            .w_full()
            .flex_none()
            .p_2()
            .rounded(px(10.))
            .bg(shade(0xfff4df))
            .text_color(shade(TEXT))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .child(text),
            )
            .child(
                Button::new("dismiss")
                    .ghost()
                    .compact()
                    .size(px(24.))
                    .rounded(px(8.))
                    .icon(icon("x", 14.))
                    .accessibility_label(tr("关闭提示", "Dismiss"))
                    .on_click(cx.listener(move |this, _, w, cx| {
                        if this.sid() != sid || this.notice != local {
                            return;
                        }
                        if local.is_some() {
                            this.notice = None;
                        } else if let Some((issue, expected)) = &host {
                            this.host_notices.dismiss(*issue, expected);
                        }
                        w.focus(&this.focus, cx);
                        cx.notify();
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{HostNotices, Issue, NoticeView::*};

    #[test]
    fn recoveries_and_dismissals_only_clear_the_matching_warning() {
        let mut n = HostNotices::default();
        let audio = AudioFailed {
            detail: "old".into(),
        };
        n.update(audio.clone());
        n.update(CaptureFailed {
            detail: "video".into(),
        });
        n.update(Awdl { active: true });
        n.update(MissingPermissions {
            screen: false,
            input: true,
        });
        assert_eq!(n.visible(false).unwrap().0, Issue::Permissions);
        assert_eq!(n.visible(true).unwrap().0, Issue::Capture);
        n.update(CaptureRecovered);
        assert_eq!(n.visible(true).unwrap().0, Issue::Audio);
        n.update(AudioFailed {
            detail: "new".into(),
        });
        n.dismiss(Issue::Audio, &audio);
        assert_eq!(n.visible(true).unwrap().0, Issue::Audio);
        n.update(AudioRecovered);
        assert_eq!(n.visible(false).unwrap().0, Issue::Permissions);
        n.update(MissingPermissions {
            screen: false,
            input: false,
        });
        assert_eq!(n.visible(false).unwrap().0, Issue::Awdl);
        n.update(Awdl { active: false });
        assert!(n.visible(false).is_none());
    }

    #[test]
    fn screen_access_matters_in_watch_and_peer_details_are_bounded() {
        let mut n = HostNotices::default();
        n.update(NoDisplays);
        let denied = MissingPermissions {
            screen: true,
            input: true,
        };
        n.update(denied.clone());
        assert_eq!(n.visible(true).unwrap().0, Issue::Permissions);
        n.dismiss(Issue::Permissions, &denied);
        assert_eq!(n.visible(true).unwrap().0, Issue::NoDisplays);
        n.displays_available();
        n.update(CaptureFailed {
            detail: "\n\u{202e}x".repeat(200),
        });
        let Some((_, CaptureFailed { detail })) = n.visible(true) else {
            panic!()
        };
        assert_eq!(detail, &"x".repeat(80));
    }
}
