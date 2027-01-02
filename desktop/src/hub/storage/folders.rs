//! Read-only folder inventory. The running host's data directory can differ
//! from the current user's, even when this window is only a controller.
use super::*;
use crate::startup::{Installation, StartupMode};
#[cfg(windows)]
use airhand_host::{runtime::virtual_display, winsvc};
use airhand_paths::DesktopPaths;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Folder {
    Controller,
    Preferences,
    UserHost,
    #[cfg(windows)]
    ServiceHost,
    #[cfg(windows)]
    VirtualDisplay,
    Program,
    #[cfg(windows)]
    Conpty,
    Updates,
    Logs,
    Runtime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    InUse,
    Created,
    Missing,
    #[cfg(windows)]
    Installed,
    #[cfg(windows)]
    NotInstalled,
    Unavailable,
}

struct Entry {
    folder: Folder,
    path: Option<PathBuf>,
    status: Status,
}

pub(super) struct Folders {
    user: [Entry; 3],
    #[cfg(windows)]
    system: Option<[Entry; 2]>,
    program: Vec<Entry>,
    temporary: [Entry; 3],
}

impl Folders {
    pub(super) fn inspect(paths: &DesktopPaths, mode: StartupMode) -> Self {
        use Folder::*;
        let inspect = |folder: Folder| folder.inspect(paths, mode);
        let mut program = Vec::new();
        if !mode.isolated {
            program.push(inspect(Program));
            #[cfg(windows)]
            program.push(inspect(Conpty));
        }
        Self {
            user: [Controller, Preferences, UserHost].map(inspect),
            #[cfg(windows)]
            system: (!mode.isolated).then(|| [ServiceHost, VirtualDisplay].map(inspect)),
            program,
            temporary: [Updates, Logs, Runtime].map(inspect),
        }
    }
}

impl Folder {
    fn label(self) -> &'static str {
        match self {
            Self::Controller => tr("控制端资料", "Controller profile"),
            Self::Preferences => tr("个人偏好", "Preferences"),
            Self::UserHost => tr("用户被控端", "User host"),
            #[cfg(windows)]
            Self::ServiceHost => tr("系统服务被控端", "Service host"),
            #[cfg(windows)]
            Self::VirtualDisplay => tr("虚拟显示器配置", "Virtual display"),
            Self::Program => tr("程序目录", "Program folder"),
            #[cfg(windows)]
            Self::Conpty => tr("终端增强组件", "ConPTY add-on"),
            Self::Updates => tr("更新缓存", "Update cache"),
            Self::Logs => tr("日志", "Logs"),
            Self::Runtime => tr("运行时", "Runtime"),
        }
    }

    fn resolve(self, paths: &DesktopPaths, mode: StartupMode) -> Option<PathBuf> {
        #[cfg(windows)]
        use airhand_paths::machine;
        Some(match self {
            Self::Program if mode.isolated => return None,
            #[cfg(windows)]
            Self::ServiceHost | Self::VirtualDisplay | Self::Conpty if mode.isolated => {
                return None;
            }
            Self::Controller => paths.controller.clone(),
            Self::Preferences => paths.preferences.clone(),
            // For an all-users installation paths.host belongs to the service,
            // even when the executable was started with --controller.
            Self::UserHost if mode.install == Installation::Service && !mode.isolated => {
                airhand_paths::user_host_dir().ok()?
            }
            Self::UserHost => paths.host.clone(),
            #[cfg(windows)]
            Self::ServiceHost => {
                machine::check_host_dir().ok()?;
                machine::host_dir().ok()?
            }
            #[cfg(windows)]
            Self::VirtualDisplay => machine::virtual_display_dir().ok()?,
            Self::Program => std::env::current_exe().ok()?.parent()?.to_owned(),
            #[cfg(windows)]
            Self::Conpty => crate::components::conpty_dir().ok()?,
            Self::Updates => paths.cache.join("updates"),
            Self::Logs => paths.logs.clone(),
            Self::Runtime => paths.runtime.clone(),
        })
    }

    fn inspect(self, paths: &DesktopPaths, mode: StartupMode) -> Entry {
        let path = self.resolve(paths, mode);
        let access = path
            .as_deref()
            .map_or(Status::Unavailable, directory_status);
        let status = match self {
            Self::Controller | Self::Preferences | Self::Program => access.in_use(),
            Self::UserHost if mode.share && !mode.service() => access.in_use(),
            Self::Logs if std::env::var_os("AIRHAND_LOG_FILE").as_deref() == Some("1".as_ref()) => {
                access.in_use()
            }
            #[cfg(windows)]
            Self::ServiceHost if !mode.isolated => access.for_service(winsvc::state()),
            #[cfg(windows)]
            Self::Conpty if access == Status::Missing => Status::NotInstalled,
            #[cfg(windows)]
            Self::VirtualDisplay if access == Status::Missing && !virtual_display::recorded() => {
                Status::NotInstalled
            }
            _ => access,
        };
        Entry {
            folder: self,
            path,
            status,
        }
    }
}

fn directory_status(path: &Path) -> Status {
    if !path.is_absolute() {
        return Status::Unavailable;
    }
    // Check the containing directory too: in particular, never follow a
    // replaced cache root into another location to reach cache/updates.
    for dir in path.parent().into_iter().chain([path]) {
        match dir.symlink_metadata() {
            Ok(m) if m.is_dir() && !airhand_paths::is_link(&m) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Status::Missing,
            _ => return Status::Unavailable,
        }
    }
    if path.read_dir().is_ok() {
        Status::Created
    } else {
        Status::Unavailable
    }
}

impl Status {
    fn in_use(self) -> Self {
        match self {
            Self::Created => Self::InUse,
            _ => self,
        }
    }

    #[cfg(windows)]
    fn for_service(self, state: winsvc::State) -> Self {
        // Uninstalling may retain the host identity. Keep that folder accessible.
        match state {
            winsvc::State::Missing if self == Self::Missing => Self::NotInstalled,
            winsvc::State::Running => self.in_use(),
            _ => self,
        }
    }

    fn can_open(self) -> bool {
        match self {
            Self::Created | Self::InUse => true,
            #[cfg(windows)]
            Self::Installed => true,
            _ => false,
        }
    }

    fn badge(self) -> Div {
        let text = match self {
            Self::InUse => tr("使用中", "In use"),
            Self::Created => tr("已创建", "Created"),
            Self::Missing => tr("未创建", "Not created"),
            #[cfg(windows)]
            Self::Installed => tr("已安装", "Installed"),
            #[cfg(windows)]
            Self::NotInstalled => tr("未安装", "Not installed"),
            Self::Unavailable => tr("无法访问", "Unavailable"),
        };
        let (fg, bg) = match self {
            Self::InUse => (color(0x086148, 0x8eefd1), rgb(GREEN).opacity(0.14)),
            Self::Unavailable => (color(0x854710, 0xffcf8c), rgb(ORANGE).opacity(0.16)),
            _ => (shade(MUTED), wash()),
        };
        note(text)
            .flex_none()
            .text_size(px(12.))
            .text_color(fg)
            .bg(bg)
            .rounded_full()
            .px_2()
            .py(px(2.))
    }
}

impl Entry {
    fn row(&self, cx: &mut Context<Hub>) -> Div {
        let folder = self.folder;
        let name = folder.label();
        let path = self.path.clone();
        let display = match &path {
            Some(p) => p.display().to_string(),
            #[cfg(windows)]
            None if folder == Folder::ServiceHost => r"%ProgramData%\Airhand\host".into(),
            #[cfg(windows)]
            None if folder == Folder::VirtualDisplay => {
                r"%ProgramData%\Airhand\VirtualDisplay".into()
            }
            None => tr("路径不可用", "Path unavailable").into(),
        };
        let status = self.status;
        #[cfg(windows)]
        let status = if folder == Folder::Conpty
            && status == Status::Created
            && crate::components::installed(crate::components::Kind::Conpty, cx)
        {
            Status::Installed
        } else {
            status
        };
        let action = tr("打开", "Open");
        row()
            .child(label(name))
            .child(note(display).flex_1().min_w_0().whitespace_normal())
            .child(status.badge())
            .child(
                Button::new(("open-folder", folder as usize))
                    .small()
                    .label(action)
                    .accessibility_label(format!("{action} · {name}"))
                    .disabled(!status.can_open())
                    .on_click(cx.listener(move |hub, _, _, cx| {
                        // Revalidate on click, including machine ACLs. Keep the
                        // separator so a replacement file cannot be launched.
                        let (paths, mode) = crate::startup::storage();
                        if let Some(path) = &path
                            && folder.resolve(paths, mode).as_ref() == Some(path)
                            && directory_status(path).can_open()
                        {
                            cx.open_with_system(&path.join(""));
                        } else {
                            hub.notice = Some(
                                tr(
                                    "路径已变更或无法访问。",
                                    "The path changed or is inaccessible.",
                                )
                                .into(),
                            );
                            hub.refresh_storage(cx);
                        }
                    })),
            )
    }
}

impl Hub {
    pub(super) fn data_folders(&self, cx: &mut Context<Self>) -> Div {
        let refresh = tr("刷新文件夹和缓存", "Refresh folders and cache");
        let mut panel = panel_surface().p_5().gap_3().child(
            row()
                .justify_between()
                .child(section_title("folder-open", tr("用户数据", "User data")))
                .child(
                    Button::new("refresh-folders")
                        .small()
                        .ghost()
                        .icon(icon("refresh-cw", 15.))
                        .tooltip(refresh)
                        .accessibility_label(refresh)
                        .disabled(
                            self.storage.measuring || self.storage.pending == Some(Action::Clear),
                        )
                        .on_click(cx.listener(|hub, _, _, cx| hub.refresh_storage(cx))),
                ),
        );
        let Some(folders) = &self.storage.folders else {
            return panel.child(note(tr("正在检查文件夹…", "Checking folders…")));
        };
        let heading = |glyph, text| {
            section_title(glyph, text)
                .pt_3()
                .border_t_1()
                .border_color(shade(LINE))
        };
        panel = panel.children(folders.user.iter().map(|entry| entry.row(cx)));
        #[cfg(windows)]
        if let Some(system) = &folders.system {
            panel = panel
                .child(heading("server", tr("系统数据", "System data")))
                .children(system.iter().map(|entry| entry.row(cx)));
        }
        if !folders.program.is_empty() {
            let title = if cfg!(windows) {
                tr("程序与组件", "Program and components")
            } else {
                tr("程序文件", "Program files")
            };
            panel = panel
                .child(heading("package", title))
                .children(folders.program.iter().map(|entry| entry.row(cx)));
        }
        panel
            .child(heading("folder-clock", tr("临时数据", "Temporary data")))
            .children(folders.temporary.iter().map(|entry| entry.row(cx)))
            .child(note(tr(
                "目录按需创建，请勿分享配置文件。设置 AIRHAND_LOG_FILE=1 后启动可记录警告和错误的位置，不含消息正文。",
                "Folders are created as needed. Keep profiles private. Start with AIRHAND_LOG_FILE=1 to log warning and error locations without message text.",
            )))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DesktopPaths, Folder, Folders, Installation, StartupMode, Status, directory_status,
    };
    use std::{fs, path::Path};

    const ISOLATED: StartupMode = StartupMode {
        install: Installation::Portable,
        share: false,
        background: false,
        resident: false,
        isolated: true,
    };

    #[test]
    fn inspecting_an_empty_profile_never_provisions_folders() {
        let root = tempfile::tempdir().unwrap();
        let paths = DesktopPaths::isolated(root.path()).unwrap();
        let folders = Folders::inspect(&paths, ISOLATED);
        assert_eq!(folders.user[2].path.as_ref(), Some(&paths.host));
        assert_eq!(folders.temporary[0].path, Some(paths.cache.join("updates")));
        for entry in folders.user.iter().chain(&folders.temporary) {
            assert!(entry.path.as_ref().unwrap().starts_with(root.path()));
            assert_eq!(entry.status, Status::Missing);
            assert!(!entry.status.can_open());
        }
        #[cfg(windows)]
        assert!(folders.system.is_none());
        assert!(folders.program.is_empty());
        assert!(root.path().read_dir().unwrap().next().is_none());
    }

    #[test]
    fn program_paths_follow_the_executable_not_the_working_directory() {
        let root = tempfile::tempdir().unwrap();
        let paths = DesktopPaths::isolated(root.path()).unwrap();
        let mode = StartupMode {
            isolated: false,
            ..ISOLATED
        };
        let exe = std::env::current_exe().unwrap();
        let program = exe.parent().unwrap();
        assert_eq!(
            Folder::Program.resolve(&paths, mode).as_deref(),
            Some(program)
        );
        assert_eq!(Folder::Program.resolve(&paths, ISOLATED), None);
        #[cfg(windows)]
        {
            assert_eq!(
                Folder::Conpty.resolve(&paths, mode),
                Some(program.join("conpty"))
            );
            assert_eq!(Folder::Conpty.resolve(&paths, ISOLATED), None);
        }
    }

    #[test]
    fn existing_host_data_does_not_mean_this_window_is_sharing() {
        let root = tempfile::tempdir().unwrap();
        let paths = DesktopPaths::isolated(root.path()).unwrap();
        fs::create_dir(&paths.host).unwrap();
        let controller = StartupMode {
            isolated: false,
            ..ISOLATED
        };
        let host = StartupMode {
            share: true,
            ..controller
        };
        let status = |mode| Folder::UserHost.inspect(&paths, mode).status;
        assert_eq!(status(controller), Status::Created);
        assert!(status(controller).can_open());
        assert_eq!(status(host), Status::InUse);
        fs::remove_dir(&paths.host).unwrap();
        fs::write(&paths.host, b"not a folder").unwrap();
        assert_eq!(status(host), Status::Unavailable);
        assert!(!status(host).can_open());
        assert!(!directory_status(Path::new("relative")).can_open());
    }

    #[cfg(windows)]
    #[test]
    fn service_status_respects_retained_data_and_access_failures() {
        use airhand_host::winsvc::State;
        assert_eq!(
            Status::Missing.for_service(State::Missing),
            Status::NotInstalled
        );
        assert_eq!(Status::Missing.for_service(State::Unknown), Status::Missing);
        assert_eq!(Status::Created.for_service(State::Missing), Status::Created);
        assert_eq!(Status::Created.for_service(State::Stopped), Status::Created);
        assert_eq!(Status::Created.for_service(State::Running), Status::InUse);
        assert!(!Status::Unavailable.for_service(State::Running).can_open());
    }

    #[test]
    fn update_cache_cannot_be_opened_through_a_link() {
        let root = tempfile::tempdir().unwrap();
        let paths = DesktopPaths::isolated(root.path()).unwrap();
        let target = root.path().join("elsewhere");
        fs::create_dir_all(target.join("updates")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &paths.cache).unwrap();
        #[cfg(windows)]
        if let Err(e) = std::os::windows::fs::symlink_dir(&target, &paths.cache) {
            if e.raw_os_error() == Some(1314) {
                return; // Windows without permission to create symlinks.
            }
            panic!("{e}");
        }
        assert_eq!(directory_status(&paths.cache), Status::Unavailable);
        assert_eq!(
            Folder::Updates.inspect(&paths, ISOLATED).status,
            Status::Unavailable
        );
    }
}
