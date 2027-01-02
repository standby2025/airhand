//! Display the same worker and policy as the tray. Never derive a download
//! URL in the UI or ask the worker to install an unconfirmed candidate.

use airhand_updater::{
    Channel, UpdateProblem, UpdateState, UpdateStatus, Updater, normalize_proxy,
};
use gpui_kit::component::{
    ActiveTheme, Disableable,
    button::{Button, ButtonVariants},
    input::Input,
    progress::Progress,
    switch::Switch,
};
use gpui_kit::{prelude::*, *};

use super::{Preferences, confirm, setting};
use crate::shell::Shell;
use crate::ui::{capsule, column, icon, note, row, section, segment, tr};

const GH_PROXY: &str = "https://gh-proxy.org/";

fn problem_text(problem: &UpdateProblem) -> &'static str {
    match problem {
        UpdateProblem::Network { .. } => tr(
            "无法连接更新源。请检查网络或加速源后重试。",
            "Couldn’t reach the update source. Check the connection or proxy and retry.",
        ),
        UpdateProblem::Manifest => tr(
            "发布清单缺失或签名无效，已阻止更新。",
            "Update blocked. The signed release manifest is missing or invalid.",
        ),
        UpdateProblem::Corrupted => tr(
            "安装包未通过完整性校验，已阻止安装。",
            "Installation blocked. The package failed its integrity check.",
        ),
        UpdateProblem::Declined => tr(
            "未授权安装。准备好后可以重试。",
            "Installation wasn’t authorized. Retry when you’re ready.",
        ),
        UpdateProblem::NoPermission => tr(
            "没有权限替换 Airhand，请从发布页手动下载。",
            "Airhand can’t replace this copy. Download the update manually.",
        ),
        UpdateProblem::Install { .. } => tr(
            "安装失败。请重试或从发布页手动下载。",
            "Installation failed. Retry or download the package from the release page.",
        ),
    }
}

/// Never hold a watch read guard while calling the updater: those calls can
/// synchronously publish new state on the same hub.
fn configure(cx: &App, edit: impl FnOnce(&Updater)) -> bool {
    let Some(shell) = Shell::get(cx) else {
        return false;
    };
    let Some(updater) = shell.updater.as_ref() else {
        return false;
    };
    let current = shell.updates.borrow().clone();
    if !current.enabled || current.state.busy() {
        return false;
    }
    edit(updater);
    shell.save_update();
    true
}

impl Preferences {
    pub(super) fn watch_updates(cx: &mut Context<Self>) -> Option<Task<()>> {
        let mut rx = Shell::get(cx)?.updates.subscribe();
        if !rx.borrow().enabled {
            return None;
        }
        Some(cx.spawn(async move |this, cx| {
            while rx.changed().await.is_ok() {
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        }))
    }

    pub(super) fn updates(&self, cx: &mut Context<Self>) -> Option<Div> {
        let shell = Shell::get(cx)?;
        let status = shell.updates.borrow().clone();
        if !status.enabled {
            return None;
        }
        let panel = section("cloud-download", tr("软件更新", "Software updates"));
        if shell.updater.is_none() {
            return Some(panel.child(note(tr(
                "更新服务未能启动，请重新打开 Airhand。",
                "The updater couldn’t start. Reopen Airhand to try again.",
            ))));
        }
        let busy = status.state.busy();
        let mut channels = capsule();
        for (channel, name) in [
            (Channel::Stable, tr("正式版", "Stable")),
            (Channel::Prerelease, tr("预发布版", "Pre-release")),
        ] {
            channels = channels.child(
                segment(channel.code(), name, status.channel == channel)
                    .disabled(busy)
                    .on_click(move |_, _, cx| {
                        configure(cx, |u| u.set_source(Some(channel), None));
                    }),
            );
        }
        let auto = tr("自动检查更新", "Check automatically");
        let panel = panel
            .child(self.status_panel(&status, cx))
            .child(setting(tr("更新通道", "Channel"), channels))
            .when(status.channel == Channel::Prerelease, |s| s.child(note(tr(
                "预发布版可能不稳定。切回正式版不会降级。",
                "Pre-releases may be unstable. Switching back to Stable won’t downgrade Airhand.",
            ))))
            .child(row().gap_4().justify_between()
                .child(column().gap_1().flex_1().child(auto).child(note(tr(
                    "启动 1 分钟后检查，之后每 6 小时一次。不会自动安装。",
                    "One minute after startup, then every 6 hours. Never installs automatically.",
                ))))
                .child(Switch::new("update-auto").accessibility_label(auto)
                    .checked(status.auto_check).disabled(busy)
                    .on_change(|on, _, cx| {
                        configure(cx, |u| u.set_auto_check(*on));
                    })));
        // None means no embedded publisher key: even a direct/empty prefix
        // is not an editable setting on these builds.
        Some(match status.proxy {
            Some(prefix) => panel.child(self.proxy_options(prefix, busy, cx)),
            None => panel,
        })
    }

    fn status_panel(&self, status: &UpdateStatus, cx: &mut Context<Self>) -> Div {
        let state = &status.state;
        let label = match state {
            UpdateState::Idle => tr("尚未检查更新", "Not checked yet"),
            UpdateState::Checking => tr("正在检查更新…", "Checking for updates…"),
            UpdateState::UpToDate => tr("已是最新版本", "You’re up to date"),
            UpdateState::Available { .. } => tr("有新版本", "Update available"),
            UpdateState::Downloading { .. } => tr("正在下载…", "Downloading…"),
            UpdateState::Installing { .. } => tr("正在安装…", "Installing…"),
            UpdateState::Failed { .. } => tr("更新未完成", "Update incomplete"),
        };
        let mut title = label.to_owned();
        if let Some(release) = state.release() {
            title.push_str(&format!("  v{}", release.version));
            if release.prerelease {
                title.push_str(tr("  ·  预发布版", "  ·  Pre-release"));
            }
        }
        let mut panel = column()
            .gap_2()
            .pb_3()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                row()
                    .flex_wrap()
                    .justify_between()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(note(format!(
                        "{}  v{}",
                        tr("当前版本", "Current version"),
                        status.current
                    ))),
            );
        if let UpdateState::Failed { problem, .. } = state {
            panel = panel.child(note(problem_text(problem)).text_color(cx.theme().danger));
        }
        if let UpdateState::Downloading {
            received, total, ..
        } = *state
        {
            let mb = |bytes: u64| bytes as f64 / 1_000_000.;
            let mut progress = Progress::new("update-progress").accessibility_label(label);
            let counts = if total > 0 {
                let percent = (received.min(total) as f64 * 100. / total as f64).floor();
                progress = progress.value(percent as f32);
                format!(
                    "{percent:.0}%  ·  {:.1} / {:.1} MB",
                    mb(received),
                    mb(total)
                )
            } else {
                progress = progress.loading(true);
                format!("{:.1} MB", mb(received))
            };
            panel = panel.child(progress).child(note(counts));
        }
        let page = state.release().cloned();
        let manual = page.is_some() && !state.busy() && status.installable().is_none();
        let mut actions = row().flex_wrap();
        if let Some(release) = status.installable().cloned() {
            let install = tr("下载并安装", "Download and install");
            actions = actions.child(Button::new("update-install").primary().label(install)
                .icon(icon("download", 15.))
                .on_click(cx.listener(move |_, _, window, cx| {
                    let expected = release.clone();
                    let title = airhand_host::tr!(
                        "安装 Airhand v{}？", "Install Airhand v{}?", expected.version
                    );
                    confirm(window, cx, &title, tr(
                        "安装会停止共享、断开当前远程会话并重新启动 Airhand。请先保存工作。",
                        "Installation stops sharing, disconnects remote sessions and restarts Airhand. Save your work first.",
                    ), install, move |cx| {
                        if let Some(updater) = Shell::get(cx).and_then(|s| s.updater) {
                            updater.install(expected);
                        }
                    });
                })));
        }
        panel.child(
            actions
                .child(
                    Button::new("update-check")
                        .label(tr("检查更新", "Check now"))
                        .loading(matches!(state, UpdateState::Checking))
                        .disabled(state.busy())
                        .on_click(|_, _, cx| {
                            if let Some(shell) = Shell::get(cx)
                                && !shell.updates.borrow().state.busy()
                                && let Some(updater) = shell.updater
                            {
                                updater.check();
                            }
                        }),
                )
                .child(
                    Button::new("update-page")
                        .label(if manual {
                            tr("手动下载", "Download manually")
                        } else {
                            tr("发布页", "Releases")
                        })
                        .when(manual, |b| b.primary())
                        .icon(icon("external-link", 14.))
                        .on_click(move |_, _, cx| {
                            if let Some(updater) = Shell::get(cx).and_then(|s| s.updater) {
                                updater.open_page(page.as_ref());
                            }
                        }),
                ),
        )
    }

    fn proxy_options(&self, prefix: String, busy: bool, cx: &mut Context<Self>) -> Div {
        let custom = !prefix.is_empty() && prefix != GH_PROXY;
        let mut choices = capsule();
        for (value, label) in [("", tr("GitHub 直连", "Direct")), (GH_PROXY, "GH-Proxy")] {
            choices = choices.child(
                segment(label, label, prefix == value && !self.editing_proxy)
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_proxy(value.to_owned(), cx);
                    })),
            );
        }
        let initial = if custom {
            prefix.clone()
        } else {
            String::new()
        };
        choices = choices.child(
            segment(
                "update-custom",
                tr("自定义", "Custom"),
                custom || self.editing_proxy,
            )
            .disabled(busy)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.editing_proxy = true;
                this.proxy
                    .update(cx, |input, cx| input.set_value(initial.clone(), window, cx));
                cx.focus_view(&this.proxy, window);
                cx.notify();
            })),
        );
        let mut panel = column()
            .gap_2()
            .child(setting(tr("更新加速源", "Update proxy"), choices));
        if self.editing_proxy {
            let draft = self.proxy.read(cx).value();
            let valid = normalize_proxy(&draft).is_some_and(|p| !p.is_empty());
            panel = panel.child(
                row()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(Input::new(&self.proxy).disabled(busy).cleanable(true)),
                    )
                    .child(
                        Button::new("proxy-cancel")
                            .label(tr("取消", "Cancel"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.editing_proxy = false;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("proxy-apply")
                            .primary()
                            .label(tr("应用", "Apply"))
                            .disabled(!valid || busy)
                            .on_click(cx.listener(|this, _, _, cx| this.save_proxy(cx))),
                    ),
            );
            if !valid {
                panel = panel.child(
                    note(tr(
                        "请输入 HTTPS 前缀，不含凭据、查询参数或片段。",
                        "Enter an HTTPS prefix without credentials, query parameters or fragments.",
                    ))
                    .when(!draft.is_empty(), |n| n.text_color(cx.theme().danger)),
                );
            }
        } else if custom {
            panel = panel.child(note(prefix).truncate());
        }
        panel.child(note(tr(
            "仅使用信任的加速源。它可以看到你的 IP、版本和平台，也可能隐藏更新。",
            "Use a proxy you trust. It can see your IP, version and platform, and may hide updates.",
        )))
    }

    pub(super) fn save_proxy(&mut self, cx: &mut Context<Self>) {
        let value = self.proxy.read(cx).value();
        if let Some(valid) = normalize_proxy(&value).filter(|p| !p.is_empty()) {
            self.set_proxy(valid, cx);
        }
    }

    fn set_proxy(&mut self, value: String, cx: &mut Context<Self>) {
        if Shell::get(cx).is_some_and(|s| s.updates.borrow().proxy.is_some())
            && configure(cx, move |u| u.set_source(None, Some(value)))
        {
            self.editing_proxy = false;
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use airhand_updater::{Asset, Release, UpdateProblem, UpdateState, UpdateStatus};

    #[test]
    fn install_requires_an_available_release_or_a_retryable_failure() {
        let candidate = Release {
            version: "1.2.3".into(),
            prerelease: false,
            page: String::new(),
            asset: Asset::default(),
        };
        let mut status = UpdateStatus {
            enabled: true,
            can_install: true,
            ..Default::default()
        };
        assert_eq!(status.installable(), None);
        status.state = UpdateState::Available {
            release: candidate.clone(),
        };
        assert_eq!(status.installable(), Some(&candidate));
        status.can_install = false;
        assert_eq!(status.installable(), None);
        status.can_install = true;
        status.state = UpdateState::Failed {
            problem: UpdateProblem::Declined,
            release: Some(candidate.clone()),
        };
        assert_eq!(status.installable(), Some(&candidate));
        status.state = UpdateState::Failed {
            problem: UpdateProblem::NoPermission,
            release: Some(candidate.clone()),
        };
        assert_eq!(status.installable(), None);
        status.state = UpdateState::Installing { release: candidate };
        assert_eq!(status.installable(), None);
    }
}
