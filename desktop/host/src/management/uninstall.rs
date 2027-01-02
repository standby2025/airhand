//! macOS：菜单里的"卸载 Airhand…"。
//!
//! macOS 的 App 没有卸载程序，拖进废纸篓只删掉了程序本身。这里按使用指南里"卸载"一节的步骤一次做完，
//! 顺序有讲究（都是在真机上试出来的）：
//! 1. 注销登录项：要由 App 自己做；先删 App 的话，系统设置的"登录时打开"和"后台 App 活动"里都会留下失效的条目；
//! 2. 清除权限记录（`tccutil reset All <bundle ID>`）：要在 App 还在的时候做，App 删掉之后系统就找不到这个 bundle ID 了；
//! 3. 按用户选择保留或删除被控配置，清理 Metal 以 bundle ID 在系统临时 / 缓存目录里建的目录（受系统保护的跳过，
//!    见 [`is_protected`]）、Airhand 的崩溃报告、
//!    AppKit 记下的菜单栏图标位置 / 是否显示（App 自己的偏好设置，见 [`remove_preferences`]）；
//! 4. 把 App 移到废纸篓（放错了还能放回来，清空废纸篓就彻底删掉了）。
//!
//! 装过"远程控制时暂停隔空投送"的组件（见 `crate::awdl`）的话，一开始就把它拿掉：它在 /Library 里、属于 root，
//! 要输一次管理员密码（输密码的对话框里说明了是 Airhand 要移除它）。
//!
//! 某一步没做成不影响后面的步骤，最后的提示里列出来，可以按使用指南手动清理。
//! 确认之后由应用停止服务、冻结配置、移除托盘，然后再调用 [`uninstall`]。

use std::cell::Cell;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use objc2::MainThreadMarker;
use objc2_app_kit::{NSAlert, NSAlertStyle};
use objc2_foundation::{NSFileManager, NSString, NSURL};
use tracing::{info, warn};

use crate::{awdl, config, login_item};

#[derive(Clone, Copy, PartialEq, Eq)]
enum HostData {
    Keep,
    Delete,
}

thread_local! {
    // 确认和清理之间要先关窗口、停服务。只允许主线程消费这一次确认。
    static CONFIRMED: Cell<Option<HostData>> = const { Cell::new(None) };
}

/// 在主线程显示模态确认对话框。用户取消或不是从 App 包启动时返回 `false`。
pub fn confirm_uninstall() -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    CONFIRMED.set(None);
    if !crate::status::can_uninstall() {
        return false;
    }
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.setMessageText(&NSString::from_str(&tr!(
        "卸载 Airhand？",
        "Uninstall Airhand?"
    )));
    let mut text = tr!(
        "只是升级？请取消并直接替换应用。\n\n卸载会断开远程连接，关闭登录启动，移除虚拟麦克风，清除系统权限和缓存，并把应用移到废纸篓。已接收的文件、设备列表和个人偏好会保留。\n\n准备重装时可以保留本机控制码和配对。重装后，已配对的设备仍可连接。若删除本机配置，则需要重新配对。",
        "Just upgrading? Cancel and replace the app instead.\n\nUninstalling disconnects remote sessions, disables open at login, removes the virtual microphone, resets permissions, clears system caches and moves Airhand to the Trash. Received files, saved devices and personal preferences stay on this Mac.\n\nKeep this Mac’s control code and pairings if you plan to reinstall. Previously paired devices can then reconnect. Deleting host settings requires pairing again."
    );
    if awdl::present() {
        text.push_str(&tr!(
            "\n\n还会移除远程控制时暂停隔空投送的组件，要输入一次管理员密码。",
            "\n\nThe helper that pauses AirDrop during remote control is removed too, which needs an administrator password."
        ));
    }
    alert.setInformativeText(&NSString::from_str(&text));
    // 第一个按钮是默认按钮（回车）：默认是"取消"，不会一按回车就卸载了
    alert.addButtonWithTitle(&NSString::from_str(&tr!("取消", "Cancel")));
    alert.addButtonWithTitle(&NSString::from_str(&tr!(
        "卸载并保留配对",
        "Uninstall and Keep Pairings"
    )));
    let delete = alert.addButtonWithTitle(&NSString::from_str(&tr!(
        "卸载并删除本机配置",
        "Uninstall and Delete Host Settings"
    )));
    delete.setHasDestructiveAction(true);
    let answer = show(mtm, &alert);
    let choice = if answer == objc2_app_kit::NSAlertSecondButtonReturn {
        HostData::Keep
    } else if answer == objc2_app_kit::NSAlertThirdButtonReturn {
        HostData::Delete
    } else {
        return false;
    };
    CONFIRMED.set(Some(choice));
    true
}

/// 仅在 [`confirm_uninstall`] 同意、应用停止服务、冻结配置并移除托盘后在主线程调用。
/// 显示卸载结果并返回，退出进程由应用负责。
pub fn uninstall() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(choice) = CONFIRMED.take() else {
        return;
    };
    let Some(bundle) = login_item::bundle() else {
        warn!("uninstall: the app bundle is no longer available");
        return;
    };
    info!("uninstalling");
    let exe_name = std::env::current_exe()
        .ok()
        .and_then(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "airhand".into());
    let problems = run(&bundle, &exe_name, choice);
    done(mtm, &problems);
}

/// 卸载完了：说明程序在废纸篓里；没做成的步骤列出来
fn done(mtm: MainThreadMarker, problems: &[String]) {
    let alert = NSAlert::new(mtm);
    let text = if problems.is_empty() {
        alert.setMessageText(&NSString::from_str(&tr!(
            "Airhand 已卸载",
            "Airhand has been uninstalled"
        )));
        tr!(
            "Airhand 已经移到废纸篓，清空废纸篓就彻底删掉了。",
            "Airhand is in the Trash now; empty the Trash to delete it for good."
        )
    } else {
        alert.setAlertStyle(NSAlertStyle::Warning);
        alert.setMessageText(&NSString::from_str(&tr!(
            "Airhand 没有完全卸载",
            "Airhand wasn't completely uninstalled"
        )));
        let list = problems
            .iter()
            .map(|p| format!("• {p}"))
            .collect::<Vec<_>>()
            .join("\n");
        tr!(
            "下面几项没有做成，可以按使用指南里“卸载”一节手动清理：\n\n{list}",
            "These steps didn't work out; see \"Uninstalling\" in the usage guide to clean them up by hand:\n\n{list}"
        )
    };
    alert.setInformativeText(&NSString::from_str(&text));
    alert.addButtonWithTitle(&NSString::from_str(&tr!("好", "OK")));
    show(mtm, &alert);
}

fn show(mtm: MainThreadMarker, alert: &NSAlert) -> objc2_app_kit::NSModalResponse {
    // 平时只有菜单栏图标（没有窗口、不在程序坞里）：先把自己带到前面。macOS 14 起"激活"是协商式的，
    // 系统可能不让（例如用户刚才没有点过本程序），所以再把对话框放到模态面板那一层，
    // 不会躲在别的程序的窗口后面（实测：只靠激活的话，对话框可能被挡在后面，看起来像没反应）
    awdl::front_panel(mtm, &alert.window());
    alert.runModal()
}

/// 按顺序做完所有步骤，返回没做成的（给用户看的说明）
fn run(bundle: &Path, exe_name: &str, choice: HostData) -> Vec<String> {
    let id = config::BUNDLE_ID;
    let mut problems = Vec::new();
    let mut step = |what: String, r: Result<(), String>| {
        if let Err(e) = r {
            warn!("uninstall: {what}: {e}");
            problems.push(what);
        }
    };
    // Stop file writes before resetting access to the chosen folder or deleting the recovery link.
    if let Err(e) = airhand_clipboard::clipfiles::macos::shutdown() {
        let what = tr!(
            "清理未完成的文件接收（{e}）",
            "Clean up the incomplete file transfer ({e})"
        );
        step(what, Err(e.to_string()));
    }
    // App 外面、属于 root 的组件：要输管理员密码，先做（对话框里说明了是 Airhand 要移除它）
    if awdl::present() {
        step(
            tr!(
                "移除远程控制时暂停隔空投送的组件（/Library/PrivilegedHelperTools/app.airhand.awdl）",
                "Remove the helper that pauses AirDrop during remote control (/Library/PrivilegedHelperTools/app.airhand.awdl)"
            ),
            awdl::remove(),
        );
    }
    // Join the publisher before resetting permissions or deleting the bundle, including when
    // a controller still holds its microphone lease. Also sweeps objects left by a forced quit.
    step(
        tr!("移除 Airhand 虚拟麦克风", "Remove Airhand Microphone"),
        crate::runtime::mic::shutdown().map_err(|e| e.to_string()),
    );
    // 1、2 都要在 App 还在的时候做
    step(
        tr!("关掉登录时自动启动", "Turn off open at login"),
        login_item::unregister(),
    );
    step(
        tr!(
            "清除权限记录（系统设置 → 隐私与安全性）",
            "Clear the permissions (System Settings → Privacy & Security)"
        ),
        reset_permissions(id),
    );
    if choice == HostData::Delete
        && let Some(path) = config::path()
        && let Some(dir) = path.parent()
    {
        let shown = dir.display();
        step(
            tr!(
                "删除配置文件（{shown}）",
                "Delete the configuration ({shown})"
            ),
            remove_config(dir),
        );
    }
    step(
        tr!(
            "删除系统为它生成的缓存",
            "Delete the caches macOS created for it"
        ),
        remove_caches(id),
    );
    step(
        tr!("删除崩溃报告", "Delete the crash reports"),
        remove_crash_reports(exe_name),
    );
    // 菜单栏图标已经拿掉了：移除时 AppKit 对偏好设置的改写在这之前已经写完了
    step(
        tr!(
            "删除菜单栏图标的设置（~/Library/Preferences/{id}.plist）",
            "Delete the menu bar icon settings (~/Library/Preferences/{id}.plist)"
        ),
        remove_preferences(id),
    );
    let shown = bundle.display();
    step(
        tr!(
            "把 Airhand 移到废纸篓（{shown}）",
            "Move Airhand to the Trash ({shown})"
        ),
        trash(bundle),
    );
    info!(problems = problems.len(), "uninstalled");
    problems
}

/// 清除这个 App 的所有权限记录（屏幕与系统录音、辅助功能……），不影响别的 App，不需要管理员权限
fn reset_permissions(bundle_id: &str) -> Result<(), String> {
    let out = std::process::Command::new("/usr/bin/tccutil")
        .args(["reset", "All", bundle_id])
        .output()
        .map_err(|e| format!("can't run tccutil: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "tccutil: {} {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

fn remove_config(dir: &Path) -> Result<(), String> {
    if !dir.ends_with("Airhand/host") || dir.symlink_metadata().is_ok_and(|m| !m.is_dir()) {
        return Err(format!(
            "unexpected configuration directory {}",
            dir.display()
        ));
    }
    // Only the current host files belong to this operation, never the parent.
    for name in [config::FILE_NAME, ".write.lock"] {
        if let Err(e) = std::fs::remove_file(dir.join(name))
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e.to_string());
        }
    }
    let _ = std::fs::remove_dir(dir);
    Ok(())
}

/// Metal 以 bundle ID 在系统的临时 / 缓存目录（/var/folders/…/T、C）里建的目录。
/// 受系统保护的删不掉，跳过，不算没做成（见 [`is_protected`]）
fn remove_caches(bundle_id: &str) -> Result<(), String> {
    let mut errors = Vec::new();
    for dir in [
        user_dir(libc::_CS_DARWIN_USER_CACHE_DIR),
        user_dir(libc::_CS_DARWIN_USER_TEMP_DIR),
    ]
    .into_iter()
    .flatten()
    {
        // 只列出这一层的名字，不进别的 App 受保护的目录
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry
                .file_name()
                .to_str()
                .is_some_and(|n| is_cache_of(n, bundle_id))
                && !is_protected(&path)
                && let Err(e) = remove(&path)
            {
                errors.push(e);
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// 跳过受系统完整性保护（SIP）的目录。
fn is_protected(path: &Path) -> bool {
    use std::os::macos::fs::MetadataExt;
    // <sys/stat.h>：要有权利（entitlement）才能写 / 不能删除、改名
    const SF_RESTRICTED: u32 = 0x0008_0000;
    const SF_NOUNLINK: u32 = 0x0010_0000;
    std::fs::symlink_metadata(path).is_ok_and(|m| m.st_flags() & (SF_RESTRICTED | SF_NOUNLINK) != 0)
}

fn is_cache_of(name: &str, bundle_id: &str) -> bool {
    name == bundle_id
}

/// macOS 记下的崩溃报告：`~/Library/Logs/DiagnosticReports/airhand-<时间>.ips`、
/// `~/Library/Application Support/CrashReporter/airhand_<UUID>.plist`
fn remove_crash_reports(exe_name: &str) -> Result<(), String> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Ok(());
    };
    let mut errors = Vec::new();
    for dir in [
        home.join("Library/Logs/DiagnosticReports"),
        home.join("Library/Application Support/CrashReporter"),
    ] {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_str()
                .is_some_and(|n| is_crash_report_of(n, exe_name))
                && let Err(e) = remove(&entry.path())
            {
                errors.push(e);
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// App 自己的偏好设置（`~/Library/Preferences/<bundle ID>.plist`）。Airhand 不用它，平时也没有这个文件；
/// 用户按住 ⌘ 拖动过菜单栏图标（`NSStatusItem Preferred Position Item-0`）、或者在“系统设置 → 菜单栏”里
/// 关掉过它（macOS 26 起，`NSStatusItem VisibleCC Item-0`）时，AppKit 把这些记在这里。不删的话，重新安装后
/// 菜单栏图标还是藏着的。
/// 先经过 cfprefsd 删（`defaults delete`，不靠 cfprefsd 自己发现文件没了、清掉缓存），它会留下一个空文件，再把文件删掉。
/// 调用之前菜单栏图标要已经拿掉：AppKit 移除图标时会改写偏好设置，删完之后再移除会重新生成一个空文件
fn remove_preferences(bundle_id: &str) -> Result<(), String> {
    let out = std::process::Command::new("/usr/bin/defaults")
        .args(["delete", bundle_id])
        .output()
        .map_err(|e| format!("can't run defaults: {e}"))?;
    // 平时没有这个域：defaults 报 “Domain … not found”，不算错
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() && !stderr.contains("not found") {
        return Err(format!("defaults: {} {}", out.status, stderr.trim()));
    }
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Ok(());
    };
    remove(&home.join(format!("Library/Preferences/{bundle_id}.plist")))
}

fn is_crash_report_of(name: &str, exe_name: &str) -> bool {
    let Some(rest) = name.strip_prefix(exe_name) else {
        return false;
    };
    (rest.starts_with('-') && rest.ends_with(".ips"))
        || (rest.starts_with('_') && rest.ends_with(".plist"))
}

/// 移到废纸篓（和在访达里拖进去一样，还能放回来）
fn trash(path: &Path) -> Result<(), String> {
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, None)
        .map_err(|e| {
            format!(
                "can't move {} to the Trash: {} {} ({})",
                path.display(),
                e.domain(),
                e.code(),
                e.localizedDescription()
            )
        })
}

fn remove(path: &Path) -> Result<(), String> {
    let r = if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    match r {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// 本用户的系统临时 / 缓存目录（`getconf DARWIN_USER_TEMP_DIR` / `DARWIN_USER_CACHE_DIR`）
fn user_dir(name: libc::c_int) -> Option<PathBuf> {
    let mut buf = vec![0u8; 1024];
    let n = unsafe { libc::confstr(name, buf.as_mut_ptr().cast(), buf.len()) };
    if n == 0 || n > buf.len() {
        return None;
    }
    buf.truncate(n - 1);
    Some(PathBuf::from(OsString::from_vec(buf)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_its_own_caches_only() {
        let id = config::BUNDLE_ID;
        assert!(is_cache_of("app.airhand.desktop", id));
        for theirs in [
            "other+app.airhand.desktop",
            "myapp.airhand.desktop",
            "app.airhand.desktop.other",
            "app.airhand.android",
            "com.apple.metal",
        ] {
            assert!(!is_cache_of(theirs, id), "{theirs}");
        }
    }

    #[test]
    fn finds_its_own_crash_reports_only() {
        for ours in [
            "airhand-2026-11-08-231352.ips",
            "airhand_CB7C7C2B-7CB9-5D42-99A3-7CE19346F1B6.plist",
        ] {
            assert!(is_crash_report_of(ours, "airhand"), "{ours}");
        }
        for theirs in [
            "airhandx-2026-11-08-231352.ips",
            "airhand-2026-11-08.txt",
            "Safari-2026-11-08-231352.ips",
            "airhand_x.ips",
            "airhand.ips",
        ] {
            assert!(!is_crash_report_of(theirs, "airhand"), "{theirs}");
        }
    }

    /// 只删被控端的配置目录，不动独立的控制端资料。
    #[test]
    fn only_removes_host_config() {
        let dir = tempfile::tempdir().unwrap();
        let host = dir.path().join("Airhand/host");
        let controller = dir.path().join("Airhand/controller");
        std::fs::create_dir_all(&host).unwrap();
        std::fs::create_dir(&controller).unwrap();
        assert!(remove_config(&controller).is_err());
        std::fs::write(host.join(config::FILE_NAME), b"test").unwrap();
        remove_config(&host).unwrap();
        assert!(!host.exists());
        assert!(controller.exists());
    }

    /// 普通的目录、不存在的路径都不算受保护（受保护的要 root 才能设置，测试里造不出来）
    #[test]
    fn ordinary_dirs_are_not_protected() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_protected(dir.path()));
        assert!(!is_protected(&dir.path().join("missing")));
    }

    #[test]
    fn system_dirs() {
        let temp = user_dir(libc::_CS_DARWIN_USER_TEMP_DIR).unwrap();
        let cache = user_dir(libc::_CS_DARWIN_USER_CACHE_DIR).unwrap();
        assert!(temp.is_dir() && cache.is_dir(), "{temp:?} {cache:?}");
        assert_ne!(temp, cache);
    }
}
