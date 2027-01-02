//! Only the updater owns cache deletion. Device files go through the profile;
//! diagnostics are built from a separate, closed list of non-identifying fields.
use std::path::{Component, Path, PathBuf};

use super::*;

mod folders;

#[derive(Default)]
pub(super) struct Storage {
    folders: Option<folders::Folders>,
    cache_bytes: Option<u64>,
    measuring: bool,
    pending: Option<Action>,
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Clear,
    Reset,
    Export,
    Import,
    Diagnostics,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Self::Clear => tr("清理缓存…", "Clear cache…"),
            Self::Reset => tr("重置外观…", "Reset appearance…"),
            Self::Export => tr("导出 JSON…", "Export JSON…"),
            Self::Import => tr("导入 JSON…", "Import JSON…"),
            Self::Diagnostics => tr("导出诊断摘要…", "Export diagnostics…"),
        }
    }
}

fn size_label(bytes: u64) -> String {
    let (scale, unit) = match bytes {
        0..=999 => return format!("{bytes} B"),
        1_000..=999_999 => (1_000., "kB"),
        1_000_000..=999_999_999 => (1_000_000., "MB"),
        _ => (1_000_000_000., "GB"),
    };
    format!("{:.1} {unit}", bytes as f64 / scale)
}

fn json_path(path: &Path) -> bool {
    path.is_absolute()
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        && path.components().all(|component| match component {
            Component::CurDir | Component::ParentDir => false,
            #[cfg(windows)]
            Component::Prefix(prefix) => {
                use std::path::Prefix;
                matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            }
            #[cfg(windows)]
            Component::Normal(name) => !name.as_encoded_bytes().contains(&b':'),
            _ => true,
        })
}

// Never serialize ServerState: errors can contain paths, addresses or secrets.
fn diagnostics(status: &ServerState, devices: usize) -> serde_json::Value {
    let relay = match status {
        ServerState::Connecting => "connecting",
        ServerState::Connected => "connected",
        ServerState::Disconnected { .. } => "disconnected",
    };
    serde_json::json!({
        "airhand_version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "architecture": std::env::consts::ARCH,
        "relay_state": relay,
        "saved_devices": devices,
    })
}

fn save_error() -> &'static str {
    tr(
        "无法保存，请在可写的文件夹中选择新的 .json 文件名。",
        "Could not save. Choose a new .json filename in a writable folder.",
    )
}

impl Hub {
    pub(super) fn refresh_storage(&mut self, cx: &mut Context<Self>) {
        if self.storage.measuring || self.storage.pending == Some(Action::Clear) {
            return;
        }
        self.storage.measuring = true;
        let (paths, mode) = crate::startup::storage();
        let task = cx.background_spawn(async move {
            let folders = folders::Folders::inspect(paths, mode);
            (folders, airhand_updater::cache_size(&paths.cache).ok())
        });
        cx.spawn(async move |this, cx| {
            let (folders, bytes) = task.await;
            let _ = this.update(cx, |hub, cx| {
                hub.storage.folders = Some(folders);
                hub.storage.cache_bytes = bytes;
                hub.storage.measuring = false;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn storage_enabled(&self, action: Action, cx: &App) -> bool {
        self.storage.pending.is_none()
            && match action {
                Action::Clear => {
                    !self.storage.measuring && self.storage.cache_bytes.is_some_and(|n| n > 0)
                }
                Action::Export => !self.profile(cx).devices.is_empty(),
                Action::Import => !self.settings.applying,
                Action::Reset => !preferences::resetting(cx),
                _ => true,
            }
    }

    fn storage_button(&self, action: Action, cx: &mut Context<Self>) -> Button {
        Button::new(action.label())
            .label(action.label())
            .disabled(!self.storage_enabled(action, cx))
            .loading(self.storage.pending == Some(action))
            .on_click(cx.listener(move |this, _, w, cx| {
                if this.storage_enabled(action, cx) {
                    this.storage.pending = Some(action);
                    this.notice = None;
                    cx.notify();
                    this.storage_action(action, w, cx);
                }
            }))
    }

    fn storage_action(&mut self, action: Action, w: &mut Window, cx: &mut Context<Self>) {
        let (title, detail, accept) = match action {
            Action::Clear => (
                tr("清理更新缓存？", "Clear the update cache?"),
                tr(
                    "只删除本次安装中已过期的未完成下载，不影响正在下载的更新、安装包或设置。",
                    "Delete only stale, incomplete downloads for this installation. Active downloads, installers and settings are kept.",
                ),
                tr("清理", "Clear"),
            ),
            Action::Reset => (
                tr("重置当前用户的外观？", "Reset your appearance settings?"),
                tr(
                    "语言和主题将跟随系统，动效和工具栏将恢复默认。重启后将使用默认窗口大小。设备、配对和服务器设置不变。",
                    "Use the system language and theme and reset motion and the toolbar. Window size resets on restart. Devices, pairings and relays are kept.",
                ),
                tr("重置", "Reset"),
            ),
            Action::Import => {
                let picker = cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some(
                        tr(
                            "选择 Airhand 设备 JSON 文件",
                            "Select an Airhand device JSON file",
                        )
                        .into(),
                    ),
                });
                self.pick_file(action, cx, async move {
                    Ok(picker.await??.and_then(|paths| paths.into_iter().next()))
                });
                return;
            }
            Action::Export | Action::Diagnostics => {
                let name = if action == Action::Export {
                    "airhand-devices.json"
                } else {
                    "airhand-diagnostics.json"
                };
                // Let the native dialog choose its usual save location rather
                // than exposing the contents of a private profile by default.
                let picker = cx.prompt_for_new_path(Path::new(""), Some(name));
                self.pick_file(action, cx, async move { picker.await? });
                return;
            }
        };
        let answer = w.prompt(
            PromptLevel::Warning,
            title,
            Some(detail),
            &[
                PromptButton::cancel(tr("取消", "Cancel")),
                PromptButton::ok(accept),
            ],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let accepted = matches!(answer.await, Ok(1));
            if accepted && action == Action::Reset {
                let Ok(reset) = this.update(cx, |_, cx| preferences::reset(cx)) else {
                    return;
                };
                let result = reset.await;
                let _ = this.update(cx, |hub, cx| {
                    hub.storage.pending = None;
                    hub.notice = Some(
                        match result {
                            Ok(()) => tr(
                                "已重置外观。重启 Airhand 后将使用默认窗口大小。",
                                "Appearance reset. Restart Airhand to use the default window size.",
                            ),
                            Err(_) => tr(
                                "外观重置未完成，请稍后重试。",
                                "Appearance reset did not finish. Try again later.",
                            ),
                        }
                        .into(),
                    );
                    cx.notify();
                });
                return;
            }
            let _ = this.update(cx, |hub, cx| {
                if accepted && action == Action::Clear {
                    hub.clear_cache(cx);
                    return;
                }
                hub.storage.pending = None;
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_cache(&mut self, cx: &mut Context<Self>) {
        let cache = &crate::startup::paths().cache;
        let task = cx.background_spawn(async move { airhand_updater::clear_cache(cache) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |hub, cx| {
                hub.storage.pending = None;
                hub.notice = Some(match result {
                    Ok(n) => format!("{} {}", tr("已释放", "Space freed:"), size_label(n)),
                    Err(_) => tr(
                        "未能完成清理，请稍后重试。",
                        "Could not finish clearing the cache. Try again later.",
                    )
                    .into(),
                });
                hub.refresh_storage(cx);
            });
        })
        .detach();
    }

    fn pick_file(
        &self,
        action: Action,
        cx: &mut Context<Self>,
        picker: impl Future<Output = anyhow::Result<Option<PathBuf>>> + 'static,
    ) {
        cx.spawn(async move |this, cx| {
            let result = picker.await;
            let _ = this.update(cx, |hub, cx| {
                hub.storage.pending = None;
                cx.notify();
                let path = match result {
                    Ok(None) => return,
                    Err(_) => {
                        hub.notice = Some(
                            tr("无法打开文件选择器。", "Could not open the file picker.").into(),
                        );
                        return;
                    }
                    Ok(Some(path)) => path,
                };
                if !json_path(&path) {
                    hub.notice = Some(
                        tr(
                            "请选择本机上的 .json 文件。",
                            "Choose a local file with the .json extension.",
                        )
                        .into(),
                    );
                    return;
                }
                if action == Action::Diagnostics {
                    hub.export_diagnostics(path, cx);
                } else {
                    hub.device_file(action, path, cx);
                }
            });
        })
        .detach();
    }

    fn export_diagnostics(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.storage.pending = Some(Action::Diagnostics);
        let summary = diagnostics(
            &self.workspace.read(cx).status,
            self.profile(cx).devices.len(),
        );
        let task = cx.background_spawn(async move {
            airhand_paths::write_new(&path, &serde_json::to_vec_pretty(&summary)?)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |hub, cx| {
                hub.storage.pending = None;
                hub.notice = Some(
                    if result.is_ok() {
                        tr("已保存诊断摘要。", "Diagnostics saved.")
                    } else {
                        save_error()
                    }
                    .into(),
                );
                cx.notify();
            });
        })
        .detach();
    }

    fn device_file(&mut self, action: Action, path: PathBuf, cx: &mut Context<Self>) {
        self.storage.pending = Some(action);
        let task = self.edit_profile(cx, move |p| match action {
            Action::Export => p.export_devices(&path),
            Action::Import => p.import_exported_devices(&path),
            _ => unreachable!("not a device file operation"),
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |hub, cx| {
                hub.storage.pending = None;
                hub.notice = Some(match result {
                    Ok(n) if action == Action::Export => {
                        format!("{} {n}", tr("已导出设备：", "Devices exported:"))
                    }
                    Err(_) if action == Action::Export => save_error().into(),
                    Ok(n) => format!(
                        "{} {n} · {}",
                        tr("已导入设备：", "Devices imported:"),
                        tr(
                            "左侧显示局域网设备及已配置服务器上的设备。导入不会添加服务器。",
                            "The sidebar shows LAN devices and devices on configured relays. Importing does not add relays."
                        )
                    ),
                    Err(_) => tr(
                        "导入失败，请选择 Airhand 导出的设备 JSON 文件。",
                        "Import failed. Choose a device JSON file exported by Airhand.",
                    )
                    .into(),
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn storage_page(&self, cx: &mut Context<Self>) -> Div {
        let measuring = self.storage.measuring;
        let size = if measuring {
            tr("正在计算…", "Calculating…").into()
        } else {
            self.storage
                .cache_bytes
                .map(size_label)
                .unwrap_or_else(|| tr("大小未知", "Size unavailable").into())
        };
        let cache = section("hard-drive", tr("更新缓存", "Update cache"))
            .child(
                row()
                    .flex_wrap()
                    .justify_between()
                    .child(
                        row()
                            .child(note(tr("可清理", "Reclaimable")))
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(size)),
                    )
                    .child(
                        row()
                            .child(
                                Button::new("refresh-cache")
                                    .icon(icon("refresh-cw", 15.))
                                    .label(tr("刷新", "Refresh"))
                                    .disabled(
                                        measuring || self.storage.pending == Some(Action::Clear),
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| this.refresh_storage(cx))),
                            )
                            .child(self.storage_button(Action::Clear, cx)),
                    ),
            )
            .child(note(tr(
                "仅统计本次安装中已过期的未完成下载，不含正在下载的更新和安装包。",
                "Only stale, incomplete downloads for this installation are counted. Active downloads and installers are excluded.",
            )));
        let devices = section("monitor", tr("已保存的设备", "Saved devices"))
            .child(note(tr(
                "新的 JSON 文件以明文保存所有设备的名称、控制码、局域网地址、服务器地址和偏好设置，不含配对凭据。请妥善保管。导入只添加新设备，请核实地址并按需重新配对。",
                "A new JSON file stores all device names, codes, LAN and relay addresses and preferences in plain text, without pairing credentials. Keep it private. Imports only add devices. Verify addresses and pair again if needed.",
            )))
            .child(row().flex_wrap()
                .child(self.storage_button(Action::Export, cx))
                .child(self.storage_button(Action::Import, cx)));
        let report = section("activity", tr("诊断摘要", "Diagnostics"))
            .child(note(tr(
                "仅将版本、系统、架构、服务器连接状态和设备数量保存到新的 JSON 文件。不含日志、路径、标识符或凭据。不会上传。",
                "Save the version, OS, architecture, relay connection state and device count to a new JSON file. No logs, paths, identifiers or credentials. Nothing is uploaded.",
            )))
            .child(row().child(self.storage_button(Action::Diagnostics, cx)));
        let appearance = section("rotate-ccw", tr("重置窗口偏好", "Reset window preferences"))
            .child(note(tr(
                "恢复默认语言、主题、动效、工具栏和窗口大小，不影响设备或服务器设置。",
                "Reset the language, theme, motion, toolbar and window size without changing devices or relays.",
            )))
            .child(row().child(self.storage_button(Action::Reset, cx)));
        column()
            .gap_4()
            .child(self.data_folders(cx))
            .child(cache)
            .child(devices)
            .child(report)
            .child(appearance)
    }
}

#[cfg(test)]
mod tests {
    use super::{ServerState, diagnostics, json_path, size_label};
    use std::path::Path;

    #[test]
    fn diagnostics_include_only_the_documented_fields() {
        let status = ServerState::Disconnected {
            reason: airhand_link::Problem::failed("secret /profile/path 123456 relay.example"),
        };
        assert_eq!(
            diagnostics(&status, 2),
            serde_json::json!({
                "airhand_version": env!("CARGO_PKG_VERSION"),
                "os": std::env::consts::OS,
                "architecture": std::env::consts::ARCH,
                "relay_state": "disconnected",
                "saved_devices": 2,
            })
        );
    }

    #[test]
    fn json_picker_requires_an_absolute_json_filename() {
        let root = Path::new(if cfg!(windows) {
            r"C:\synthetic"
        } else {
            "/synthetic"
        });
        assert!(json_path(&root.join("sample.JSON")));
        assert!(!json_path(Path::new("relative.json")));
        assert!(!json_path(&root.join("sample.json.txt")));
        assert!(!json_path(&root.join("sample.txt")));
        assert!(!json_path(&root.join("../sample.json")));
        #[cfg(windows)]
        assert!(!json_path(&root.join("profile.dat:stream.json")));
    }

    #[test]
    fn cache_sizes_distinguish_small_files_from_empty_cache() {
        assert_eq!(size_label(0), "0 B");
        assert_eq!(size_label(1), "1 B");
        assert_eq!(size_label(1_500_000), "1.5 MB");
    }
}
