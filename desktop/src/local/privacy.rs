pub(super) use airhand_host::runtime::virtual_display::settings::Change;
use airhand_host::{config::PrivacyPolicy, status::PrivacySettings};

use super::*;

impl Local {
    fn privacy_option(
        &self,
        id: &'static str,
        label: &'static str,
        selected: bool,
        change: Change,
        cx: &mut Context<Self>,
    ) -> Button {
        self.choice(
            id,
            label,
            selected,
            Action::SetPrivacySettings { change },
            cx,
        )
        .when(self.choosing_image(), |b| b.disabled(true))
    }

    fn choosing_image(&self) -> bool {
        #[cfg(windows)]
        return self.display.reading;
        #[cfg(not(windows))]
        false
    }

    pub(super) fn privacy(&self, value: PrivacySettings, cx: &mut Context<Self>) -> Div {
        use PrivacyPolicy::*;
        let mut card = section("eye-off", tr("防窥模式", "Privacy mode"));
        let mut choices = row().flex_wrap();
        for (choice, id, label) in [
            (Disabled, "privacy-off", tr("禁止使用", "Disallow")),
            (Manual, "privacy-manual", tr("手动开启", "Manual")),
            (
                Automatic,
                "privacy-auto",
                tr("连接时自动开启", "On desktop connection"),
            ),
        ] {
            choices = choices.child(self.privacy_option(
                id,
                label,
                choice == value.policy,
                Change::Policy(choice),
                cx,
            ));
        }
        let hint = match value.policy {
            Disabled => tr(
                "控制端不能开启防窥模式。",
                "Controllers can’t turn on privacy mode.",
            ),
            Manual => tr(
                "控制端可以在会话中开启，也可以在“我的设备”里设置连接时开启。",
                "Controllers can enable it during a session or request it on connection from My devices.",
            ),
            Automatic => tr(
                "远程桌面开始时尝试一次。临时关闭后，重连或其他设备加入不会再次开启。正在使用扩展屏时不会自动开启。",
                "Tries once when remote desktop control starts. Reconnecting or adding another device won’t turn it back on. Skipped while a wireless display is in use.",
            ),
        };
        card = card.child(note(tr(
            "防窥会隐藏本机桌面，默认停用本机键鼠。禁止使用会立即退出防窥模式。",
            "Hide this desktop and, by default, block local input. Disallowing privacy mode turns it off immediately.",
        ))).child(choices).child(note(hint));
        #[cfg(windows)]
        if let Some(saver) = value.saver
            && value.policy != Disabled
        {
            card = card.child(self.privacy_method(value, saver, cx));
            if saver && self.display.invalid_image {
                return card;
            }
        }
        if let Some(status) = self.feedback(Field::Privacy, cx) {
            card = card.child(status);
        } else if value.failed {
            card = card.child(
                note(tr(
                    "防窥设置未保存，请重试。",
                    "Couldn’t save privacy settings. Try again.",
                ))
                .text_color(cx.theme().danger),
            );
        } else if value.revision != 0 && !self.choosing_image() {
            card = card.child(
                row()
                    .child(icon("check", 14.).text_color(rgb(GREEN)))
                    .child(note(tr("防窥设置已保存", "Privacy settings saved"))),
            );
        }
        card
    }

    #[cfg(windows)]
    fn privacy_method(&self, value: PrivacySettings, saver: bool, cx: &mut Context<Self>) -> Div {
        let hint = if saver {
            tr(
                "不改变显示器布局、分辨率或刷新率。指针、锁屏、UAC 和部分置顶窗口仍可能可见。图片只保存在本机，供使用此安装的所有用户共用。",
                "Keeps the current layout, resolution and refresh rate. The pointer, lock screen, UAC prompts and some topmost windows may still be visible. Images stay on this computer and are shared by all users of this installation.",
            )
        } else if self.state.virtual_display_gpu.is_some() {
            tr(
                "切换到虚拟显示器，物理屏幕无信号，可隐藏锁屏和 UAC 提示。窗口位置可能变化。",
                "Switches to a virtual display. Physical monitors lose signal, hiding the lock screen and UAC prompts. Windows may move.",
            )
        } else {
            tr(
                "隔离需要为所有用户安装 Airhand 和虚拟显示器驱动。隐私屏保无需驱动。",
                "Isolation requires Airhand and the virtual display driver installed for all users. The privacy screen works without the driver.",
            )
        };
        let mut group = column()
            .gap_3()
            .pt_3()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(tr("防窥方式", "Privacy method"))
            .child(
                row()
                    .flex_wrap()
                    .child(self.privacy_option(
                        "privacy-screen",
                        tr("隐私屏保", "Privacy screen"),
                        saver,
                        Change::Saver(true),
                        cx,
                    ))
                    .child(self.privacy_option(
                        "privacy-isolate",
                        tr("物理屏幕隔离", "Display isolation"),
                        !saver,
                        Change::Saver(false),
                        cx,
                    )),
            )
            .child(note(hint));
        if !saver && crate::components::missing(crate::components::Kind::Vdd, cx) {
            group = group.child(crate::components::guide(
                "isolation-component",
                tr(
                    "请先在本机安装 VDD，或改用隐私屏保。",
                    "Install VDD here or use the privacy screen instead.",
                ),
            ));
        }
        if saver {
            if let Some(usb) = value.saver_usb {
                let enabled = self.state.usb_keyboard_mouse != Some(false);
                let detail = if enabled {
                    tr(
                        "需要 usbip-win2。USB 输入就绪时仅遮挡画面，本机键鼠也能操作。设备不可用时恢复拦截并改用兼容输入。",
                        "Requires usbip-win2. While USB input is ready, the screen stays covered but local input also works. Otherwise Airhand blocks local input again and uses software input.",
                    )
                } else {
                    tr(
                        "需要先开启“优先使用 USB HID 键鼠”。当前选择会保留。",
                        "Turn on “Prefer USB HID keyboard and mouse” first. Your choice here is remembered.",
                    )
                };
                group = group.child(self.toggle(
                    tr(
                        "隐私屏保下允许 USB HID 键鼠",
                        "Allow USB HID input with the privacy screen",
                    ),
                    detail,
                    usb,
                    enabled && !self.choosing_image() && !self.pending(Field::Usb),
                    Action::SetPrivacySettings {
                        change: Change::SaverUsb(!usb),
                    },
                    cx,
                ));
                if enabled && usb && crate::components::missing(crate::components::Kind::Usbip, cx)
                {
                    group = group.child(crate::components::guide(
                        "saver-usb-component",
                        tr(
                            "安装 usbip-win2 后才能使用 USB 输入。",
                            "Install usbip-win2 to use USB input.",
                        ),
                    ));
                }
            }
            group = group.child(self.image_picker(value.image, cx));
        }
        group.child(note(tr(
            "下次开启防窥模式时使用所选方式。",
            "The method applies next time privacy mode starts.",
        )))
    }
}
