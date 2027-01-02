//! A window id belongs only to the host's latest list. Neither thumbnails
//! nor global desktop input are needed to browse or select an application.
use super::*;
use airhand_proto::session::AppWindow;
use toolbar::glass::{Bar, action};

#[derive(Default)]
pub(super) struct Applications {
    pub choices: Option<Vec<AppWindow>>,
    pub state: Option<ApplicationState>,
    selected: Option<AppWindow>,
    search: Option<Entity<InputState>>,
}

impl Applications {
    fn selected_id(&self) -> Option<u32> {
        self.selected.as_ref().map(|app| app.id)
    }

    fn matches(&self, cx: &App) -> Vec<&AppWindow> {
        let filter = self
            .search
            .as_ref()
            .map(|s| s.read(cx).value().trim().to_lowercase())
            .unwrap_or_default();
        self.choices
            .iter()
            .flatten()
            .filter(|app| filter.is_empty() || app.title.to_lowercase().contains(&filter))
            .collect()
    }

    fn resize(&self, sid: u32, id: u32, area: VideoRect, dpi: f32) -> Option<Command> {
        let app = self.selected.as_ref()?;
        let frame = app.frame.as_ref()?;
        if id != app.id
            || !frame.resizable
            || frame.maximized
            || !matches!(
                self.state,
                Some(ApplicationState::Active | ApplicationState::Inactive)
            )
        {
            return None;
        }
        let [_, _, w, h] = area.pixels(dpi);
        if !(64..=16384).contains(&w) || !(64..=16384).contains(&h) {
            return None;
        }
        let size = [w as u32, h as u32];
        (size != [app.width, app.height]).then_some(Command::Application {
            sid,
            window: Some(id),
            size: Some(size),
        })
    }
}

impl Remote {
    fn clear_app(&mut self, w: &mut Window) {
        self.release();
        self.stop_sharing();
        self.switch_panel(w);
        self.clear_video(w);
        self.apps.selected = None;
        self.apps.state = None;
        self.performance = Default::default();
        self.encoder = None;
        self.notice = None;
    }

    pub(super) fn applications_event(
        &mut self,
        state: ApplicationState,
        windows: Vec<AppWindow>,
        first_seq: u32,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            state,
            ApplicationState::Active | ApplicationState::Inactive | ApplicationState::Minimized
        ) {
            let Some(app) = windows.into_iter().next() else {
                return;
            };
            if self.apps.selected_id() != Some(app.id) {
                return;
            }
            if self.apps.state != Some(state) {
                if state != ApplicationState::Active {
                    self.release();
                }
                if state == ApplicationState::Minimized {
                    self.stop_sharing();
                    self.switch_panel(w);
                }
                self.notice = match state {
                    ApplicationState::Minimized => Some(
                        tr(
                            "窗口已最小化，请还原。",
                            "Window minimized. Choose Restore.",
                        )
                        .into(),
                    ),
                    ApplicationState::Inactive => Some(
                        tr(
                            "点击画面或激活窗口后再输入。",
                            "Click the picture or activate the window to type.",
                        )
                        .into(),
                    ),
                    _ => None,
                };
            }
            self.apps.state = Some(state);
            self.apps.selected = Some(app);
            if self.surfaces[0].is_none() {
                self.start_stream(0, Some(first_seq), w);
            }
            return;
        }
        self.clear_app(w);
        self.apps.state = Some(state);
        self.apps.choices = Some(windows);
        if self.apps.search.is_none() {
            let search = field(tr("按窗口标题搜索", "Search window titles"), "", w, cx);
            cx.subscribe_in(&search, w, |this, _, e: &FieldEvent, w, cx| {
                if matches!(e, FieldEvent::PressEnter { .. })
                    && let [app] = this.apps.matches(cx).as_slice()
                {
                    this.select_app(app.id, w, cx);
                }
                cx.notify();
            })
            .detach();
            self.apps.search = Some(search);
        }
    }

    fn select_app(&mut self, id: u32, w: &mut Window, cx: &mut Context<Self>) {
        if self.view_only
            || !w.is_window_active()
            || self.apps.selected.is_some()
            || self.apps.state == Some(ApplicationState::Locked)
        {
            return;
        }
        let Some(sid) = self.sid() else { return };
        let Some(app) = self
            .apps
            .choices
            .iter()
            .flatten()
            .find(|a| a.id == id)
            .cloned()
        else {
            return;
        };
        // Do not trust resize metadata from a list. Wait for the selected
        // window report and its first decoded frame before enabling input.
        self.apps = Applications {
            selected: Some(app),
            ..Default::default()
        };
        self.send(Command::Application {
            sid,
            window: Some(id),
            size: None,
        });
        w.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn application_buttons(&self, bar: &mut Bar, cx: &Context<Self>) {
        if self.view_only {
            return;
        }
        if let Some(id) = self.apps.selected_id() {
            let title = if self.apps.state == Some(ApplicationState::Minimized) {
                tr("还原窗口", "Restore")
            } else {
                tr("激活窗口", "Activate")
            };
            bar.push(
                action(cx, "activate", "app-window", title).on_click(cx.listener(
                    move |this, _, w, cx| {
                        if !this.view_only
                            && this.apps.selected_id() == Some(id)
                            && let Some(sid) = this.sid()
                        {
                            this.send(Command::Application {
                                sid,
                                window: Some(id),
                                size: None,
                            });
                        }
                        w.focus(&this.focus, cx);
                    },
                )),
            );
            if self.interactive()
                && self
                    .apps
                    .selected
                    .as_ref()
                    .and_then(|a| a.frame.as_ref())
                    .is_some_and(|f| f.resizable && !f.maximized)
            {
                // A one-shot request, never a response to a host size update,
                // a decoder resolution change, a render, or a window move.
                bar.push(
                    action(
                        cx,
                        "resize-app",
                        "square-dimensions",
                        tr(
                            "将远程窗口调整为当前显示区域大小",
                            "Resize remote window to this viewport",
                        ),
                    )
                    .on_click(cx.listener(move |this, _, w, cx| {
                        if w.is_window_active()
                            && this.interactive()
                            && let Some(sid) = this.sid()
                            && let Some(command) =
                                this.apps
                                    .resize(sid, id, this.viewport(w), w.scale_factor())
                        {
                            this.release();
                            this.send(command);
                        }
                        w.focus(&this.focus, cx);
                    })),
                );
            }
        }
        let title = if self.apps.choices.is_some() {
            tr("刷新列表", "Refresh")
        } else {
            tr("选择窗口", "Choose window")
        };
        bar.push(
            action(cx, "choose", "refresh-cw", title).on_click(cx.listener(|this, _, w, cx| {
                if this.view_only || !w.is_window_active() {
                    return;
                }
                let Some(sid) = this.sid() else { return };
                this.clear_app(w);
                this.apps.choices = Some(Vec::new());
                this.send(Command::Application {
                    sid,
                    window: None,
                    size: None,
                });
                w.focus(&this.focus, cx);
                cx.notify();
            })),
        )
    }

    pub(super) fn applications(&self, cx: &mut Context<Self>) -> AnyElement {
        let apps = self.apps.matches(cx);
        let status = match self.apps.state {
            None => tr("正在获取窗口列表…", "Loading windows…"),
            Some(ApplicationState::Locked) => {
                tr("对方设备已锁定。", "The remote device is locked.")
            }
            Some(ApplicationState::Closed) => {
                tr("上一个窗口已关闭。", "The previous window closed.")
            }
            Some(ApplicationState::Failed) => tr(
                "无法采集上一个窗口，请选择其他窗口。",
                "Cannot capture that window. Choose another.",
            ),
            _ if self.apps.choices.as_ref().is_none_or(Vec::is_empty) => tr(
                "没有可用的窗口，请在对方打开应用后刷新。",
                "No windows available. Open an application remotely, then refresh.",
            ),
            _ if apps.is_empty() => tr("没有匹配的窗口。", "No matching windows."),
            _ => tr(
                "仅显示窗口标题和大小。",
                "Only window titles and sizes are listed.",
            ),
        };
        column()
            .flex_1()
            .w_full()
            .min_h_0()
            .p_8()
            .gap_3()
            .bg(session_material())
            .text_color(shade(TEXT))
            .child(heading(tr("选择对方的窗口", "Choose a remote window")))
            .children(
                self.apps
                    .search
                    .as_ref()
                    .map(|field| Input::new(field).cleanable(true)),
            )
            .child(note(status))
            .child(
                column()
                    .id("apps")
                    .min_h_0()
                    .flex_1()
                    .w_full()
                    .gap_2()
                    .overflow_y_scroll()
                    .children(apps.into_iter().map(|app| {
                        let id = app.id;
                        Button::new(("app", id as usize))
                            .label(format!("{}   ·   {}×{}", app.title, app.width, app.height))
                            .icon(icon("app-window", 17.))
                            .on_click(cx.listener(move |this, _, w, cx| this.select_app(id, w, cx)))
                    })),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{AppWindow, ApplicationState, Applications, Command, VideoRect};
    use airhand_proto::session::AppFrame;

    #[test]
    fn resize_requires_capability_current_selection_and_live_window() {
        let mut apps = Applications {
            selected: Some(AppWindow {
                id: 5,
                title: "app".into(),
                width: 640,
                height: 480,
                frame: None,
            }),
            state: Some(ApplicationState::Active),
            ..Default::default()
        };
        let area = VideoRect {
            left: 0.,
            top: 54.,
            width: 800.,
            height: 600.,
        };
        assert!(apps.resize(7, 5, area, 1.).is_none());
        apps.selected.as_mut().unwrap().frame = Some(AppFrame {
            resizable: true,
            maximized: false,
            caption_height: 28,
            drag: vec![],
        });
        assert_eq!(
            apps.resize(7, 5, area, 1.5),
            Some(Command::Application {
                sid: 7,
                window: Some(5),
                size: Some([1200, 900])
            })
        );
        assert!(apps.resize(7, 6, area, 1.).is_none());
        assert!(apps.resize(7, 5, area, 0.8).is_none());
        apps.state = Some(ApplicationState::Minimized);
        assert!(apps.resize(7, 5, area, 1.).is_none());
        apps.state = Some(ApplicationState::Active);
        apps.selected
            .as_mut()
            .unwrap()
            .frame
            .as_mut()
            .unwrap()
            .maximized = true;
        assert!(apps.resize(7, 5, area, 1.).is_none());
    }
}
