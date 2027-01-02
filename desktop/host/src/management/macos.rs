//! macOS 权限和登录项。系统对话框在主线程上打开，查询和配置写入留在后台。

use std::sync::atomic::Ordering;
use std::time::Duration;

use tracing::{info, warn};

use crate::status::{self, StatusHub};
use crate::{EXITING, config, login_item, runtime};

/// 被控端启动后在主线程调用一次。只当控制端时不要申请被控端的权限。
pub fn mac_startup(hub: StatusHub) {
    // 只查询辅助功能也可能让系统登记它。先发出录屏请求，再开始监视两项权限。
    let permissions = hub.clone();
    runtime::macos::request_screen_then(move || watch_permissions(permissions));
    login_item_startup(hub);
}

/// macOS：屏幕录制、辅助功能权限变化时刷新托盘和主页的未授权提示。
fn watch_permissions(hub: StatusHub) {
    // ScreenCaptureKit 的回调在系统主队列上，并不保证已进入 Tokio 运行时。
    std::thread::spawn(move || {
        let mut last = None;
        let mut startup = runtime::macos::StartupPrompt::default();
        while !EXITING.load(Ordering::Acquire) {
            let now = runtime::macos::permissions();
            if last != Some(now) {
                info!(screen = now.screen, input = now.input, "macOS permissions");
                last = Some(now);
                hub.send_modify(|st| st.missing_permissions = status::Permissions::missing(now));
                if startup.should_request_input(now) {
                    dispatch2::DispatchQueue::main()
                        .exec_async(runtime::macos::request_input_if_needed);
                }
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

pub(super) fn set_autostart(hub: StatusHub, on: bool) {
    login_item::run_async(move || {
        if EXITING.load(Ordering::Acquire) {
            return;
        }
        match login_item::set(on, true) {
            Ok(s) => {
                info!(state = ?s, "open at login changed");
                record_login_item(s);
                hub.send_modify(|st| st.login_item = Some(s));
            }
            Err(e) => {
                warn!("{e}");
                hub.send_modify(|_| {});
            }
        }
    });
}

/// 查询 SMAppService.status 可能让 backgroundtaskmanagementd 重读整个可执行文件（#194）。
/// 不跟着权限轮询，只在用户查看“设置 → 通用”时同步系统里的改动，不重新登记。
pub(super) fn refresh_login_item(hub: StatusHub) {
    login_item::run_async(move || {
        let before = hub.borrow().login_item;
        if before.is_none() || EXITING.load(Ordering::Acquire) {
            return;
        }
        let item = login_item::state();
        if item == before {
            return;
        }
        info!(state = ?item, "open at login changed in System Settings");
        if let Some(s) = item {
            record_login_item(s);
        }
        hub.send_modify(|st| st.login_item = item);
    });
}

/// macOS：启动时查一下登录时自动启动的状态。第一次从"应用程序"文件夹运行时（config.toml 里还没有 `autostart`）
/// 和 Windows 一样默认打开，只做这一次：之后用户在菜单或者系统设置里关掉了就一直关着（见 [`login_item`]）。
fn login_item_startup(hub: StatusHub) {
    use login_item::State;
    login_item::run_async(move || {
        let mut state = login_item::state();
        if !EXITING.load(Ordering::Acquire) && config::autostart_default_pending() {
            match state {
                Some(State::Off) => match login_item::set(true, false) {
                    Ok(s) => {
                        info!(state = ?s, "open at login: on by default (first run from the Applications folder)");
                        record_login_item(s);
                        state = Some(s);
                    }
                    // 没记下来：下次启动再试
                    Err(e) => warn!("{e}"),
                },
                // 已经登记过（例如删掉重装）：照现在的记下来，不改
                Some(s @ (State::On | State::NeedsApproval)) => record_login_item(s),
                // 不是 App、还不在"应用程序"文件夹里：放进去之后第一次运行时再做
                Some(State::NotInstalled) | None => {}
            }
        }
        hub.send_modify(|st| st.login_item = state);
    });
}

/// macOS：把登录时自动启动的状态记进 config.toml（只是记录，以系统设置为准）
fn record_login_item(s: login_item::State) {
    let on = match s {
        login_item::State::On => true,
        login_item::State::Off | login_item::State::NeedsApproval => false,
        login_item::State::NotInstalled => return,
    };
    if let Err(e) = config::save_autostart(on) {
        warn!("can't save the open at login setting: {e:#}");
    }
}
