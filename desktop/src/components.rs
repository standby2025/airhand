//! A single manager survives tray close/reopen. Local detection never
//! requires a network request; only visiting this tab checks GitHub.
mod drivers;
mod install;

use crate::{hub::Destination, shell::Shell, startup::StartupMode, tray::Event, ui::*};
pub use airhand_updater::components::Kind;
use airhand_updater::components::{Package, packages};
use drivers::Usage;
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, Sizable,
        button::{Button, ButtonVariants},
        menu::{DropdownMenu, PopupMenuItem},
    },
    prelude::*,
    *,
};
pub(crate) use install::conpty_dir;
use install::{Change, Inventory, Local};
use std::{
    cmp::Ordering,
    time::{Duration, Instant},
};

pub fn command() -> Option<i32> {
    install::command()
}

#[derive(Default)]
struct Entry {
    inventory: Inventory,
    supported: bool,
    releases: Option<Result<Vec<Package>, ()>>,
    selected: Option<Package>,
    show_drivers: bool,
}

impl Entry {
    fn choices(&self) -> &[Package] {
        self.releases
            .as_ref()
            .and_then(|r| r.as_deref().ok())
            .unwrap_or_default()
    }

    fn selected(&self) -> Option<&Package> {
        self.selected
            .as_ref()
            .filter(|p| self.choices().contains(p))
            .or_else(|| self.choices().first())
    }

    fn current(&self, package: &Package) -> bool {
        matches!(&self.inventory.local, Local::Installed(v)
            if package.kind().compare(package.version(), v) == Some(Ordering::Equal))
    }

    fn allows(&self, kind: Kind, change: &Change) -> bool {
        self.supported
            && self.inventory.permits(kind, change)
            && match change {
                Change::Install(pkg) => self.choices().contains(pkg),
                _ => true,
            }
    }
}

#[derive(Clone, Copy)]
enum Outcome {
    Installed,
    Removed,
    Deleted,
    Cancelled,
    Failed,
}

struct Manager {
    events: async_channel::Sender<Event>,
    entries: [Entry; 3],
    isolated: bool,
    scanning: bool,
    check_after_scan: bool,
    checking: usize,
    last_check: Option<(Instant, String)>,
    action: Option<Kind>,
    result: Option<(Kind, Outcome)>,
    configured_proxy: String,
}
impl Global for Manager {}

impl Manager {
    fn proxy(&self, cx: &App) -> String {
        Shell::get(cx)
            .and_then(|s| s.updates.borrow().proxy.clone())
            .unwrap_or_else(|| self.configured_proxy.clone())
    }

    fn busy(&self) -> bool {
        self.scanning || self.action.is_some()
    }
}

pub fn init(mode: StartupMode, events: async_channel::Sender<Event>, cx: &mut App) {
    cx.set_global(Manager {
        events,
        entries: Kind::ALL.map(|_| Entry::default()),
        isolated: mode.isolated,
        scanning: false,
        check_after_scan: false,
        checking: 0,
        last_check: None,
        action: None,
        result: None,
        configured_proxy: String::new(),
    });
    scan(cx);
}

fn scan(cx: &mut App) {
    let state = cx.global_mut::<Manager>();
    if state.scanning || state.action.is_some() {
        return;
    }
    state.scanning = true;
    let isolated = state.isolated;
    let job = cx.background_spawn(async move {
        let proxy = if !isolated && airhand_host::config::path().is_some_and(|p| p.is_file()) {
            airhand_host::config::settings().update_proxy.clone()
        } else {
            String::new()
        };
        let statuses = Kind::ALL.map(|kind| {
            let inventory = install::probe(kind).unwrap_or_else(|e| {
                tracing::warn!("cannot detect {kind:?}: {e:#}");
                Inventory::default()
            });
            (inventory, install::supported(kind))
        });
        (proxy, statuses)
    });
    cx.spawn(async move |cx| {
        let (proxy, statuses) = job.await;
        cx.update(|cx| {
            let state = cx.global_mut::<Manager>();
            state.configured_proxy = proxy;
            state.scanning = false;
            for (entry, (inventory, supported)) in state.entries.iter_mut().zip(statuses) {
                entry.inventory = inventory;
                entry.supported = supported;
            }
            if std::mem::take(&mut state.check_after_scan) {
                releases(cx);
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

pub fn visit(cx: &mut App) {
    let state = cx.global::<Manager>();
    let cached = state.last_check.as_ref().is_some_and(|(when, proxy)| {
        when.elapsed() < Duration::from_secs(15 * 60) && *proxy == state.proxy(cx)
    });
    if cached || state.isolated {
        scan(cx);
    } else {
        check(cx);
    }
}

fn check(cx: &mut App) {
    let state = cx.global_mut::<Manager>();
    if state.action.is_some() || state.checking != 0 {
        return;
    }
    state.check_after_scan = true;
    scan(cx);
    cx.refresh_windows();
}

fn releases(cx: &mut App) {
    let proxy = cx.global::<Manager>().proxy(cx);
    let state = cx.global_mut::<Manager>();
    state.checking = Kind::ALL.len();
    state.last_check = Some((Instant::now(), proxy.clone()));
    state.result = None;
    let installed = state.entries.each_mut().map(|entry| {
        entry.releases = None;
        entry.inventory.version().map(str::to_owned)
    });
    for (kind, installed) in Kind::ALL.into_iter().zip(installed) {
        let prefix = proxy.clone();
        let job = cx.background_spawn(async move { packages(kind, &prefix, installed.as_deref()) });
        cx.spawn(async move |cx| {
            let result = job
                .await
                .map_err(|e| tracing::warn!("checking {kind:?}: {e}"));
            cx.update(|cx| {
                let state = cx.global_mut::<Manager>();
                state.checking -= 1;
                state.entries[kind as usize].releases = Some(result);
                cx.refresh_windows();
            });
        })
        .detach();
    }
}

pub fn missing(kind: Kind, cx: &App) -> bool {
    cx.try_global::<Manager>().is_some_and(|s| {
        let inventory = &s.entries[kind as usize].inventory;
        inventory.can_install(kind)
            && !inventory.foreign()
            && !inventory.drivers.iter().any(|d| d.usage == Usage::Bound)
            && matches!(inventory.local, Local::Absent | Local::Damaged)
    })
}

/// Reuse the component manager's local verification, not just the presence of a directory.
pub fn installed(kind: Kind, cx: &App) -> bool {
    cx.try_global::<Manager>().is_some_and(|s| {
        matches!(
            s.entries[kind as usize].inventory.local,
            Local::Installed(_)
        )
    })
}

pub fn open(cx: &App) {
    let _ = cx
        .global::<Manager>()
        .events
        .try_send(Event::Navigate(Destination::Components));
}

pub fn guide(id: &'static str, text: &'static str) -> Div {
    row()
        .flex_wrap()
        .child(note(text).flex_1().min_w_0())
        .child(
            Button::new(id)
                .small()
                .label(tr("管理组件", "Manage components"))
                .on_click(|_, _, cx| open(cx)),
        )
}

fn title(kind: Kind) -> &'static str {
    match kind {
        Kind::Vdd => tr("虚拟显示器 · VDD", "Virtual display · VDD"),
        Kind::Usbip => tr("虚拟 USB · usbip-win2", "Virtual USB · usbip-win2"),
        Kind::Conpty => tr("终端增强 · ConPTY", "Terminal · ConPTY"),
    }
}

fn description(kind: Kind) -> &'static str {
    match kind {
        Kind::Vdd => tr(
            "无线扩展屏、无屏控制和物理屏幕隔离。",
            "Wireless displays, headless access and display isolation.",
        ),
        Kind::Usbip => tr(
            "USB 键鼠、手柄、麦克风、摄像头及 OBS 输出。",
            "USB input, gamepads, microphones, cameras and OBS output.",
        ),
        Kind::Conpty => tr(
            "改善终端颜色和鼠标兼容性。未安装时使用系统版。",
            "Improves terminal color and mouse support. Falls back to Windows.",
        ),
    }
}

fn warning(kind: Kind) -> &'static str {
    match kind {
        Kind::Vdd => tr(
            "请先结束虚拟屏和物理隔离会话。需管理员确认，完成后请退出并重新打开 Airhand。",
            "End virtual display and isolation sessions first. Administrator approval is required. Restart Airhand afterwards.",
        ),
        Kind::Usbip => tr(
            "USBip 是系统共享组件。安装程序会移除旧版及其驱动，USB 设备可能短暂断开，其他应用也会受影响。需要管理员确认，建议完成后重启电脑。",
            "USBip is shared. Setup removes the previous version and its drivers. USB devices may disconnect briefly, affecting other apps. Administrator approval is required. Restart Windows afterwards.",
        ),
        Kind::Conpty => tr(
            "请先结束远程终端。仅更改 Airhand 使用的增强包，不会修改 Windows 自带的 ConPTY。",
            "End remote terminals first. Only Airhand’s optional package changes, not Windows ConPTY.",
        ),
    }
}

fn install_label(kind: Kind, local: &Local, version: &str) -> &'static str {
    match local {
        Local::Damaged => tr("修复", "Repair"),
        Local::Installed(v) => match kind.compare(version, v) {
            Some(Ordering::Greater) => tr("升级", "Upgrade"),
            Some(Ordering::Less) => tr("降级", "Downgrade"),
            _ => tr("重装", "Reinstall"),
        },
        _ => tr("安装", "Install"),
    }
}

fn confirm(kind: Kind, change: Change, label: &'static str, w: &mut Window, cx: &mut App) {
    let state = cx.global::<Manager>();
    let entry = &state.entries[kind as usize];
    if state.busy() || state.isolated || !entry.allows(kind, &change) {
        return;
    }
    let expected = entry.inventory.clone();
    let proxy = state.proxy(cx);
    let current = match &expected.local {
        Local::Installed(v) if !v.is_empty() => format!("{} {v}\n", tr("当前", "Installed")),
        _ => String::new(),
    };
    let (version, source) = match &change {
        Change::Install(p) => (
            format!(" {}", package_label(p)),
            format!("GitHub · {}\n", kind.repo()),
        ),
        Change::Remove => (String::new(), String::new()),
        Change::Bind(d) | Change::Delete(d) => (
            format!(" {} ({})", d.version, d.oem),
            tr("Windows 驱动库\n", "Windows Driver Store\n").to_owned(),
        ),
    };
    let question = format!("{label} {}{version}?", title(kind));
    let warning = if matches!(change, Change::Delete(_)) {
        tr(
            "仅删除选中的系统驱动包。其他应用也可能需要它。Windows 正在使用的驱动包不会被强制删除。",
            "Remove only this system driver package. Other apps may need it. Packages in use won’t be forcibly removed.",
        )
    } else {
        warning(kind)
    };
    let mut detail = format!("{current}{source}\n{warning}");
    if kind == Kind::Vdd {
        let build = match &change {
            Change::Install(p) => Some(kind.installed_version(p.version())),
            Change::Bind(d) => Some(d.version.as_str()),
            _ => None,
        };
        if build.is_some_and(|v| kind.compare("26.12.3", v) == Some(Ordering::Greater)) {
            detail.push_str(tr(
                "\n此版本不支持同时添加多块虚拟屏。",
                "\nThis build does not support multiple virtual displays.",
            ));
        }
    }
    let answer = w.prompt(
        PromptLevel::Warning,
        &question,
        Some(&detail),
        &[
            PromptButton::cancel(tr("取消", "Cancel")),
            PromptButton::ok(label),
        ],
        cx,
    );
    cx.spawn(async move |cx| {
        if !matches!(answer.await, Ok(1)) {
            return;
        }
        let success = match change {
            Change::Remove => Outcome::Removed,
            Change::Delete(_) => Outcome::Deleted,
            _ => Outcome::Installed,
        };
        let Some(job) = cx.update(|cx| {
            let state = cx.global::<Manager>();
            let entry = &state.entries[kind as usize];
            if state.busy()
                || state.proxy(cx) != proxy
                || state.isolated
                || entry.inventory != expected
                || !entry.allows(kind, &change)
            {
                return None;
            }
            let state = cx.global_mut::<Manager>();
            state.action = Some(kind);
            state.result = None;
            cx.refresh_windows();
            Some(cx.background_spawn(async move { install::apply(kind, expected, change, &proxy) }))
        }) else {
            return;
        };
        let result = match job.await {
            Ok(()) => success,
            Err(e) if install::cancelled(&e) => Outcome::Cancelled,
            Err(e) => {
                tracing::warn!("component {kind:?}: {e:#}");
                Outcome::Failed
            }
        };
        cx.update(|cx| {
            let state = cx.global_mut::<Manager>();
            state.action = None;
            state.result = Some((kind, result));
            scan(cx);
            cx.refresh_windows();
        });
    })
    .detach();
}

fn package_label(p: &Package) -> String {
    let build = p.kind().installed_version(p.version());
    if build == p.version() {
        format!("v{build}")
    } else {
        format!("v{} ({build})", p.version())
    }
}

fn version_picker(kind: Kind, selected: &Package, busy: bool) -> impl IntoElement {
    let id = kind as usize;
    let version = format!("v{}", selected.version());
    Button::new(("component-version", id))
        .small()
        .accessibility_label(format!(
            "{} · {} {version}",
            title(kind),
            tr("安装版本", "Target version")
        ))
        .label(version)
        .icon(icon("chevron-down", 13.))
        .disabled(busy)
        .dropdown_menu(move |mut menu, _, cx| {
            let entry = &cx.global::<Manager>().entries[id];
            for (index, p) in entry.choices().iter().enumerate() {
                let suffix = if entry.current(p) {
                    tr(" · 已安装", " · Installed")
                } else if index == 0 {
                    tr(" · 最新", " · Latest")
                } else {
                    ""
                };
                let p = p.clone();
                menu = menu.item(
                    PopupMenuItem::new(format!("{}{suffix}", package_label(&p)))
                        .checked(entry.selected() == Some(&p))
                        .on_click(move |_, _, cx| {
                            let state = cx.global_mut::<Manager>();
                            if !state.busy()
                                && !state.isolated
                                && state.entries[id].choices().contains(&p)
                            {
                                state.entries[id].selected = Some(p.clone());
                                cx.refresh_windows();
                            }
                        }),
                );
            }
            menu
        })
}

fn actions(kind: Kind, entry: &Entry, busy: bool) -> Div {
    let id = kind as usize;
    let can_install = entry.inventory.can_install(kind);
    let mut actions = row().flex_wrap();
    if let Some(selected) = entry.selected() {
        let label = install_label(kind, &entry.inventory.local, selected.version());
        let pkg = selected.clone();
        actions = actions.child(version_picker(kind, selected, busy)).child(
            Button::new(("install-component", id))
                .small()
                .when(can_install && !entry.current(&pkg), |b| b.primary())
                .label(label)
                .disabled(busy || !can_install)
                .on_click(move |_, w, cx| {
                    confirm(kind, Change::Install(pkg.clone()), label, w, cx)
                }),
        );
        if let Some(current) = entry
            .choices()
            .iter()
            .find(|p| entry.current(p) && *p != selected)
        {
            let current = current.clone();
            let label = tr("重装当前版", "Reinstall current");
            actions = actions.child(
                Button::new(("reinstall-component", id))
                    .small()
                    .label(label)
                    .disabled(busy || !can_install)
                    .on_click(move |_, w, cx| {
                        confirm(kind, Change::Install(current.clone()), label, w, cx)
                    }),
            );
        }
    } else if !can_install && entry.inventory.local == Local::Absent {
        actions = actions.child(
            Button::new(("install-component", id))
                .small()
                .label(tr("安装", "Install"))
                .disabled(true),
        );
    }
    if matches!(entry.inventory.local, Local::Installed(_) | Local::Damaged) {
        let label = tr("卸载", "Uninstall");
        actions = actions.child(
            Button::new(("remove-component", id))
                .ghost()
                .small()
                .label(label)
                .disabled(busy)
                .on_click(move |_, w, cx| confirm(kind, Change::Remove, label, w, cx)),
        );
    }
    actions
}

fn driver_list(kind: Kind, entry: &Entry, busy: bool) -> Div {
    use drivers::Role;
    let id = kind as usize;
    let list = &entry.inventory.drivers;
    let versions = list.chunk_by(|a, b| a.version == b.version).count();
    let mut view = column().gap_1().items_start().child(
        Button::new(("component-drivers", id))
            .ghost()
            .xsmall()
            .icon(icon(
                if entry.show_drivers {
                    "chevron-down"
                } else {
                    "chevron-right"
                },
                13.,
            ))
            .label(format!(
                "{} · {} {versions} · {} {}",
                tr("Windows 驱动库", "Windows Driver Store"),
                tr("版本数", "Versions:"),
                tr("驱动包数", "Packages:"),
                list.len()
            ))
            .on_click(move |_, _, cx| {
                let entry = &mut cx.global_mut::<Manager>().entries[id];
                entry.show_drivers = !entry.show_drivers;
                cx.refresh_windows();
            }),
    );
    if !entry.show_drivers {
        return view;
    }
    for d in list {
        let role = match d.role {
            Role::Display => "MttVDD",
            Role::Controller => "USBip UDE",
            Role::Filter => tr("USBip 筛选器", "USBip filter"),
        };
        let mut line = row()
            .w_full()
            .flex_wrap()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(wash())
            .child(note(format!("{role} {} · {}", d.version, d.oem)).text_color(shade(TEXT)));
        let bound = d.usage == Usage::Bound;
        if bound {
            line = line.child(note(tr("当前绑定", "Bound")));
        } else if d.usage == Usage::Protected {
            line = line.child(note(tr("受保护", "Protected")));
        }
        if kind == Kind::Vdd && entry.supported && !entry.inventory.foreign() {
            let d = d.clone();
            let label = if bound {
                tr("本地重装", "Reinstall locally")
            } else {
                tr("使用此版本", "Use this version")
            };
            line = line.child(
                Button::new(SharedString::from(format!("bind-{}", d.oem)))
                    .xsmall()
                    .label(label)
                    .disabled(busy || !entry.allows(kind, &Change::Bind(d.clone())))
                    .on_click(move |_, w, cx| confirm(kind, Change::Bind(d.clone()), label, w, cx)),
            );
        }
        if entry.allows(kind, &Change::Delete(d.clone())) {
            let d = d.clone();
            let label = tr("删除驱动包", "Delete package");
            line = line.child(
                Button::new(SharedString::from(format!("delete-{}", d.oem)))
                    .ghost()
                    .xsmall()
                    .label(label)
                    .disabled(busy)
                    .on_click(move |_, w, cx| {
                        confirm(kind, Change::Delete(d.clone()), label, w, cx)
                    }),
            );
        }
        view = view.child(line);
    }
    view
}

fn item(kind: Kind, state: &Manager, cx: &App) -> Div {
    let entry = &state.entries[kind as usize];
    let id = kind as usize;
    let inventory = &entry.inventory;
    let local = match &inventory.local {
        Local::Absent if kind == Kind::Conpty => tr("使用系统版", "Windows built-in").to_owned(),
        Local::Absent if inventory.foreign() => {
            tr("其他应用已安装", "Installed by another app").to_owned()
        }
        Local::Absent if inventory.drivers.iter().any(|d| d.usage == Usage::Bound) => tr(
            "驱动已绑定 · 无安装记录",
            "Driver bound · No installer registration",
        )
        .to_owned(),
        Local::Absent if !inventory.drivers.is_empty() => {
            tr("仅驱动库中有包", "Driver Store only").to_owned()
        }
        Local::Absent => tr("未安装", "Not installed").to_owned(),
        Local::ConflictingUsb(_) => tr("安装记录冲突", "Conflicting registrations").to_owned(),
        Local::Damaged => tr("需要修复", "Needs repair").to_owned(),
        Local::Unknown if state.scanning => tr("检测中…", "Detecting…").to_owned(),
        Local::Unknown => tr("无法检测", "Detection failed").to_owned(),
        Local::Installed(v) => {
            if v.is_empty() {
                tr("已安装 · 版本未知", "Installed · unknown version").to_owned()
            } else {
                format!("{} {v}", tr("当前", "Installed"))
            }
        }
    };
    let status = match entry.choices().first() {
        Some(p) if entry.current(p) => {
            format!("{local}   ·   {}", tr("已是最新版本", "Up to date"))
        }
        Some(p) => format!("{local}   ·   {} {}", tr("最新", "Latest"), p.version()),
        None if matches!(entry.releases, Some(Err(()))) => {
            format!("{local}   ·   {}", tr("检查失败", "Check failed"))
        }
        None if state.checking > 0 => {
            format!("{local}   ·   {}", tr("正在获取版本…", "Loading versions…"))
        }
        None => local,
    };
    let mut info = column()
        .min_w_0()
        .gap_2()
        .child(
            row()
                .flex_wrap()
                .gap_1()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title(kind)))
                .child(
                    Button::new(("component-source", id))
                        .ghost()
                        .xsmall()
                        .icon(icon("external-link", 13.))
                        .tooltip(kind.repo())
                        .accessibility_label(kind.repo())
                        .on_click(move |_, _, cx| {
                            cx.open_url(&format!("https://github.com/{}/releases", kind.repo()))
                        }),
                )
                .child(note(status).text_color(shade(TEXT))),
        )
        .child(note(description(kind)));
    let busy = state.busy() || state.isolated || inventory.vdd_in_use;
    if let Local::ConflictingUsb(apps) = &inventory.local {
        for app in apps {
            info = info.child(note(format!("USBip {} · {}", app.version, app.location)));
        }
        info = info.child(note(tr(
            "USBip 的卸载程序会移除系统共享驱动，不能单独卸载某条记录。请先在 Windows 中检查这些安装。",
            "USBip removes shared drivers across versions. Review the conflicting installations in Windows first.",
        ))).child(row().child(Button::new("usbip-windows-apps").small()
            .label(tr("打开已安装的应用", "Open installed apps"))
            .disabled(busy)
            .on_click(|_, _, cx| cx.open_url("ms-settings:appsfeatures"))));
    } else if inventory.foreign() {
        for d in inventory.displays.iter().filter(|d| !d.owned) {
            info = info.child(note(format!("MttVDD {} · {}", d.version, d.instance)));
        }
        info = info.child(note(tr(
            "检测到其他应用的 MttVDD。为避免中断其显示器，请先在原应用中移除，再刷新。",
            "Another app owns an MttVDD device. Remove it in that app and refresh to avoid disrupting its displays.",
        )));
        info = info.child(
            row().child(
                Button::new("component-device-manager")
                    .small()
                    .label(tr("打开设备管理器", "Open Device Manager"))
                    .disabled(state.busy() || state.isolated)
                    .on_click(|_, _, _| {
                        if let Err(e) = drivers::open_device_manager() {
                            tracing::warn!("cannot open Device Manager: {e:#}");
                        }
                    }),
            ),
        );
    } else if !entry.supported && !state.scanning {
        info = info.child(note(tr(
            "当前 Windows 版本或架构不支持。",
            "Unsupported Windows version or architecture.",
        )));
    } else if state.action == Some(kind) {
        info = info.child(note(tr("正在处理…", "Working…")));
    } else if inventory.local != Local::Unknown {
        if inventory.vdd_in_use {
            info = info.child(note(tr(
                "虚拟屏正在使用。请结束虚拟屏和物理隔离会话后，点击「检查更新」重新检测。",
                "Virtual display in use. End virtual display and isolation sessions, then check for updates again.",
            )));
        }
        if !inventory.can_install(kind) {
            info = info.child(note(tr(
                "安装或更换 VDD 需要「为所有用户安装」Airhand。当前可查看版本、卸载 Airhand 的驱动或清理闲置驱动包。",
                "Install Airhand for all users to install or change VDD. You can still view versions, uninstall the driver or remove unused packages.",
            )));
        }
        info = info.child(actions(kind, entry, busy));
        if inventory.can_install(kind)
            && inventory.version().is_some()
            && !entry.choices().is_empty()
            && !entry.choices().iter().any(|p| entry.current(p))
        {
            info = info.child(note(tr(
                "近期发布中没有当前版本的可验证安装包，可选择其他版本替换。",
                "No verified installer for this version in recent releases. Choose another version to replace it.",
            )));
        }
    }
    if !inventory.drivers.is_empty() {
        info = info.child(driver_list(kind, entry, busy));
    } else if inventory.store_error {
        info = info.child(note(tr(
            "无法读取 Windows 驱动库。",
            "Could not read the Windows Driver Store.",
        )));
    }
    if let Some((k, outcome)) = state.result
        && k == kind
    {
        let message = match outcome {
            Outcome::Failed => tr(
                "操作未完成。请检查权限、网络和设备占用，再刷新版本列表重试。",
                "Check permissions, connectivity and devices in use, then refresh and try again.",
            ),
            Outcome::Cancelled => tr("操作已取消。", "Cancelled."),
            Outcome::Removed => tr("已卸载。", "Removed."),
            Outcome::Deleted => tr("已删除所选驱动包。", "Driver package deleted."),
            Outcome::Installed if kind == Kind::Vdd => {
                tr("已安装，请重启 Airhand。", "Installed. Restart Airhand.")
            }
            Outcome::Installed if kind == Kind::Usbip => tr(
                "已安装，建议重启电脑。",
                "Installed. Restart Windows when convenient.",
            ),
            Outcome::Installed => tr(
                "已安装，下次打开终端时生效。",
                "Installed. Applies to new terminals.",
            ),
        };
        info = info.child(note(message).when(matches!(outcome, Outcome::Failed), |n| {
            n.text_color(cx.theme().danger)
        }));
    }
    info.pt_3().border_t_1().border_color(shade(LINE))
}

pub fn page(cx: &App) -> Div {
    let state = cx.global::<Manager>();
    let source = if state.proxy(cx).is_empty() {
        tr("GitHub 直连", "GitHub · direct")
    } else {
        tr("已使用 GitHub 加速源", "GitHub proxy enabled")
    };
    let mut page = panel_surface().p_5().gap_3().child(
        row()
            .flex_wrap()
            .justify_between()
            .child(section_title("package", tr("本机组件", "Local components")))
            .child(
                row().child(note(source)).child(
                    Button::new("components-refresh")
                        .small()
                        .icon(icon("refresh-cw", 14.))
                        .label(tr("检查更新", "Check for updates"))
                        .loading(state.checking > 0)
                        .disabled(state.busy() || state.checking != 0)
                        .on_click(|_, _, cx| check(cx)),
                ),
            ),
    );
    for kind in Kind::ALL {
        page = page.child(item(kind, state, cx));
    }
    if state
        .entries
        .iter()
        .any(|e| matches!(e.releases, Some(Err(()))))
    {
        page = page.child(note(tr("未能从 GitHub 验证部分版本。请检查网络或加速源，再点击检查更新。", "Some GitHub releases couldn’t be verified. Check the network or proxy, then try again.")));
    }
    if state.isolated {
        page = page.child(note(tr(
            "预览模式下不更改本机组件。",
            "Components are read-only in preview mode.",
        )));
    }
    page
}

#[cfg(test)]
mod tests {
    use super::{Kind, Local, install_label, tr};

    #[test]
    fn actions_follow_the_target_not_the_latest_release() {
        for (kind, installed, same, older, newer) in [
            (Kind::Vdd, "26.12.3.88", "26.12.2", "25.7.23", "26.12.3"),
            (Kind::Usbip, "0.9.8.0", "0.9.8.0", "0.9.7.8", "0.9.8.1"),
            (Kind::Conpty, "1.25.100", "1.25.100", "1.25.99", "1.25.101"),
        ] {
            let local = Local::Installed(installed.into());
            assert_eq!(install_label(kind, &local, same), tr("重装", "Reinstall"));
            assert_eq!(install_label(kind, &local, older), tr("降级", "Downgrade"));
            assert_eq!(install_label(kind, &local, newer), tr("升级", "Upgrade"));
            assert_eq!(
                install_label(kind, &Local::Absent, same),
                tr("安装", "Install")
            );
            assert_eq!(
                install_label(kind, &Local::Damaged, same),
                tr("修复", "Repair")
            );
        }
    }
}
