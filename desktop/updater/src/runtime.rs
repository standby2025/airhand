//! 自动更新（桌面版）：从 GitHub Releases 查新版本，下载安装包，校验之后安装。
//!
//! * **更新源**：构建时的环境变量 `AIRHAND_UPDATE_REPO`（`owner/repo`，见 [`REPO`]）。发布流程
//!   （`.github/workflows/release.yml`）把它设成仓库自己（`sqlpxc/airhand`），发布的客户端就从这个仓库的 Releases 更新。
//!   没有设置时（自己构建的）不检查更新：发布的安装包里编译进去的是发布者的中转服务器，自己部署了服务器的人
//!   装上它就连到别人的服务器上去了；
//! * **通道**（[`Channel`]）：正式版（默认）只看正式发布的版本（GitHub 上没有标成 Pre-release、版本号不带 `-rc.N`）；
//!   预发布版也看 Pre-release，哪个版本号大就用哪个。只往新版本升级：从预发布版换回正式版不会降级，
//!   等比现在新的正式版出来了再升级；
//! * **检查**：打开了"自动检查更新"（默认打开）时，启动 1 分钟后检查一次，之后每 6 小时一次；托盘菜单、控制台里
//!   也可以马上检查。用 GitHub 的 REST API（不登录，每个 IP 每小时 60 次，够用）；
//! * **安装**：发现新版本只提示（托盘菜单、托盘图标的提示文字、控制台的设置），用户点了才下载、安装：装新版本要停下
//!   被控端，正在进行的远程控制会断开（控制端随后自动重连），不能挑用户不知道的时候装。编入更新公钥时按签名清单
//!   校验，检查和下载都可选 HTTPS 加速源。否则只直连，用 GitHub 的 SHA-256 或 SHA256SUMS.txt。各平台怎么装见 [`install`]；
//!   不能自己装的（调试构建、不是用安装包装的）打开发布页面，手动下载；
//! * 通道、加速源、自动检查由调用方保存，启动时传给 [`initial`]。
//!   安装包放在本用户、这一份安装的缓存里。只清理过期且未完成的下载。没有授权安装时，本次运行里重试会重新校验、复用安装包。

mod cache;
#[cfg(windows)]
pub mod components;
mod install;
mod manifest;
mod status;

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use semver::Version;
use serde::Deserialize;
use tokio::sync::watch;
use tracing::{info, warn};

use crate::Channel;

pub use cache::{cache_size, clear_cache};
pub use install::Target;
use install::open_url;
pub use status::{Asset, Release, StatusHub, UpdateProblem, UpdateState, UpdateStatus};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// 更新源：GitHub 仓库 `owner/repo`，构建时用环境变量 `AIRHAND_UPDATE_REPO` 指定（见模块说明）。
/// 没有设置（或者是空的）时为 `None`：不检查更新
const REPO: Option<&str> = match option_env!("AIRHAND_UPDATE_REPO") {
    Some(r) if !r.is_empty() => Some(r),
    _ => None,
};

// 写错了在编译时就报错（拼进 URL 里，只允许 GitHub 用户名、仓库名里的字符）
const _: () = assert!(
    match REPO {
        Some(r) => repo_is_valid(r),
        None => true,
    },
    "AIRHAND_UPDATE_REPO must be a GitHub repository like sqlpxc/airhand"
);

const fn repo_is_valid(s: &str) -> bool {
    let b = s.as_bytes();
    let (mut i, mut slashes, mut part) = (0, 0, 0);
    while i < b.len() {
        let c = b[i];
        if c == b'/' {
            if part == 0 {
                return false;
            }
            slashes += 1;
            part = 0;
        } else if c.is_ascii_alphanumeric() || c == b'-' || c == b'_' || c == b'.' {
            part += 1;
        } else {
            return false;
        }
        i += 1;
    }
    slashes == 1 && part > 0
}

/// 本平台的安装包在发布里叫 `Airhand_<版本>_<这个>`（见 release.yml 的"发布的文件"）
const ASSET_SUFFIX: &str = if cfg!(windows) {
    "windows-x64-setup.exe"
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    "macos-arm64.dmg"
} else if cfg!(target_os = "macos") {
    "macos-x64.dmg"
} else if cfg!(target_arch = "aarch64") {
    "linux-arm64.deb"
} else {
    "linux-x64.deb"
};

/// 启动后多久第一次自动检查（不和启动时的其它事情抢）
const FIRST_CHECK: Duration = Duration::from_secs(60);
/// 之后多久自动检查一次
const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);

// ───────────────────────────── 选版本 ─────────────────────────────

/// GitHub API 里的一个发布（只取用得到的字段）
#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    /// `sha256:<64 位十六进制>`（GitHub 2025 年起给每个文件记下的）
    #[serde(default)]
    digest: Option<String>,
}

/// tag（`v0.4.2`、`v0.4.2-rc.1`）里的版本号
fn parse_tag(tag: &str) -> Option<Version> {
    Version::parse(tag.trim().strip_prefix('v')?).ok()
}

/// GitHub、校验文件和签名清单都用 64 位十六进制表示 SHA-256。
fn parse_sha256(hash: &str) -> Option<[u8; 32]> {
    hex::FromHex::from_hex(hash.trim()).ok()
}

/// `sha256:…` → 32 字节
fn parse_digest(d: &str) -> Option<[u8; 32]> {
    parse_sha256(d.trim().strip_prefix("sha256:")?)
}

/// 从 `releases` 里挑出这个通道上比 `current` 新、有本平台安装包（`Airhand_<版本>_<suffix>`）的最新版本。
/// 文件的地址必须在 `repo` 的发布下载地址下面
fn pick(
    releases: Vec<GhRelease>,
    channel: Channel,
    current: &Version,
    repo: &str,
    suffix: &str,
) -> Option<Release> {
    let download = format!("https://github.com/{repo}/releases/download/");
    let page = format!("https://github.com/{repo}/releases/");
    releases
        .into_iter()
        .filter(|r| !r.draft)
        .filter_map(|r| {
            let v = parse_tag(&r.tag_name)?;
            let pre = r.prerelease || !v.pre.is_empty();
            if (channel == Channel::Stable && pre) || v <= *current {
                return None;
            }
            let name = format!("Airhand_{v}_{suffix}");
            let a = r.assets.iter().find(|a| a.name == name)?;
            if !a.browser_download_url.starts_with(&download) {
                return None;
            }
            let sums = r
                .assets
                .iter()
                .find(|a| {
                    a.name == "SHA256SUMS.txt" && a.browser_download_url.starts_with(&download)
                })
                .map(|a| a.browser_download_url.clone());
            let release = Release {
                version: v.to_string(),
                prerelease: pre,
                page: if r.html_url.starts_with(&page) {
                    r.html_url.clone()
                } else {
                    format!("https://github.com/{repo}/releases/tag/{}", r.tag_name)
                },
                asset: Asset {
                    name,
                    url: a.browser_download_url.clone(),
                    size: a.size,
                    sha256: a.digest.as_deref().and_then(parse_digest),
                    sums,
                },
            };
            Some((v, release))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, r)| r)
}

/// SHA256SUMS.txt（`sha256sum` 的输出：`<64 位十六进制>  <文件名>`）里 `name` 的校验值
fn sum_of(sums: &str, name: &str) -> Option<[u8; 32]> {
    sums.lines().find_map(|line| {
        let (hash, file) = line.trim().split_once(char::is_whitespace)?;
        (file.trim().trim_start_matches('*') == name)
            .then(|| parse_sha256(hash))
            .flatten()
    })
}

// ───────────────────────────── 检查、安装 ─────────────────────────────

enum Cmd {
    /// 检查（`manual`：用户点的，失败了要说）
    Check { manual: bool },
    /// 只安装用户确认过的这个发布，包括安装包的地址、大小和校验值。
    Install(Release),
    /// 打开、关掉了自动检查
    Auto,
    /// 唤醒正在等下一次检查的工作线程。
    Stop,
}

/// 后台的更新线程（[`start`]）。网络请求是阻塞的（ureq），都在这个线程上做
pub struct Updater {
    tx: mpsc::Sender<Cmd>,
    hub: StatusHub,
    stopping: watch::Sender<bool>,
}

impl Updater {
    /// 不依赖托盘、菜单和窗口按某个顺序释放 Arc。即使前面还有排队的命令，
    /// 退出也应取消尚未交给系统的安装。已启动的安装程序则必须让它自行完成。
    pub fn shutdown(&self) {
        if !self.stopping.send_replace(true) {
            let _ = self.tx.send(Cmd::Stop);
        }
    }

    /// 仅供退出时异步、有时限地等候清理。安装程序本身可能正在等本进程退出。
    pub async fn stopped(&self) {
        self.stopping.closed().await;
    }

    /// 马上检查一次（托盘菜单、控制台里点的）
    pub fn check(&self) {
        let _ = self.tx.send(Cmd::Check { manual: true });
    }

    /// A stale confirmation must not authorize the result of a later check.
    pub fn install(&self, expected: Release) {
        if self.hub.borrow().installable() == Some(&expected) {
            let _ = self.tx.send(Cmd::Install(expected));
        }
    }

    /// 换通道或加速源，先清掉原来的候选版本（包括失败重试），不让它沿用旧的下载地址。
    pub fn set_source(&self, channel: Option<Channel>, proxy: Option<String>) {
        let mut recheck = false;
        let changed = self.hub.send_if_modified(|u| {
            if matches!(
                u.state,
                UpdateState::Downloading { .. } | UpdateState::Installing { .. }
            ) {
                return false;
            }
            let channel = channel.unwrap_or(u.channel);
            let proxy = proxy.or_else(|| u.proxy.clone());
            if u.channel == channel && u.proxy == proxy {
                return false;
            }
            u.channel = channel;
            u.proxy = proxy;
            recheck = u.auto_check || u.state != UpdateState::Idle;
            if recheck {
                u.state = UpdateState::Checking;
            }
            true
        });
        if changed && recheck {
            self.check();
        }
    }

    /// 打开、关掉自动检查。记进配置文件由调用方做
    pub fn set_auto_check(&self, on: bool) {
        let changed = self.hub.send_if_modified(|s| {
            let changed = s.auto_check != on;
            s.auto_check = on;
            changed
        });
        if changed {
            info!(on, "automatic update check changed");
            let _ = self.tx.send(Cmd::Auto);
        }
    }

    /// Open the displayed release page. A manual download is never an install request.
    pub fn open_page(&self, expected: Option<&Release>) {
        if self.hub.borrow().state.release() == expected {
            open_url(&page_of(expected));
        }
    }
}

impl Drop for Updater {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 发布页面：`release` 的，或者全部发布的列表
fn page_of(release: Option<&Release>) -> String {
    match (release, REPO) {
        (Some(r), _) => r.page.clone(),
        (None, Some(repo)) => format!("https://github.com/{repo}/releases"),
        (None, None) => String::new(),
    }
}

/// 用调用方保存的设置初始化 [`StatusHub`] 的状态。没有更新公钥时只能直连。
pub fn initial(target: &Target, channel: Channel, proxy: &str, auto_check: bool) -> UpdateStatus {
    UpdateStatus {
        enabled: REPO.is_some(),
        current: VERSION.to_string(),
        channel,
        proxy: manifest::PUBLIC_KEY.map(|_| proxy.to_owned()),
        auto_check,
        can_install: target.can_install(),
        state: UpdateState::Idle,
    }
}

/// 启动更新线程。没有更新源（`REPO`）时返回 `None`。`cache_root` 是用户缓存根目录，不含 `updates`。
/// `restart`：macOS / Linux 换好了新版本之后退出
/// （重新打开由安装程序安排好了）
pub fn start(
    hub: StatusHub,
    target: Target,
    cache_root: &Path,
    restart: impl Fn() + Send + 'static,
) -> Option<Updater> {
    let repo = REPO?;
    let (tx, rx) = mpsc::channel();
    let (stopping, stop) = watch::channel(false);
    let worker = Worker {
        stop,
        hub: hub.clone(),
        repo,
        target,
        cache_root: cache_root.to_owned(),
        restart: Box::new(restart),
        agent: install::agent(),
        declined: None,
    };
    let spawned = std::thread::Builder::new()
        .name("airhand-update".into())
        .spawn(move || worker.run(rx));
    if let Err(e) = spawned {
        warn!("can't start the updater: {e}");
        return None;
    }
    Some(Updater { tx, hub, stopping })
}

struct Worker {
    stop: watch::Receiver<bool>,
    hub: StatusHub,
    repo: &'static str,
    target: Target,
    cache_root: PathBuf,
    restart: Box<dyn Fn() + Send>,
    agent: ureq::Agent,
    /// 上次用户没有授权安装的文件。只留在更新线程里，不放进界面的 UpdateState。
    declined: Option<install::Download>,
}

impl Worker {
    fn run(mut self, rx: mpsc::Receiver<Cmd>) {
        let mut next = Instant::now() + FIRST_CHECK;
        let mut swept = false;
        while !*self.stop.borrow() {
            let auto = self.hub.borrow().auto_check;
            let wait = if auto {
                next.saturating_duration_since(Instant::now())
            } else {
                CHECK_EVERY
            };
            let cmd = match rx.recv_timeout(wait) {
                Ok(cmd) => Some(cmd),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            if *self.stop.borrow() {
                break;
            }
            if !swept && (cmd.is_some() || Instant::now() >= next) {
                swept = true;
                if let Err(e) = clear_cache(&self.cache_root) {
                    warn!("can't clean up interrupted downloads: {e}");
                }
            }
            match cmd {
                Some(Cmd::Stop) => break,
                Some(Cmd::Check { manual }) => self.check(manual),
                Some(Cmd::Install(expected)) => self.install(expected),
                // 刚打开自动检查：过一会儿就查（不用等 6 小时）
                Some(Cmd::Auto) => next = next.min(Instant::now() + Duration::from_secs(5)),
                None if auto => {
                    next = Instant::now() + CHECK_EVERY;
                    if !self.hub.borrow().state.busy() {
                        self.check(false);
                    }
                }
                None => {}
            }
        }
        if let Some(file) = self.declined.take() {
            file.discard();
        }
    }

    fn set(&self, state: UpdateState) {
        self.hub.send_if_modified(|s| {
            let changed = s.state != state;
            s.state = state;
            changed
        });
    }

    /// 自动检查遇到网络错误时保留之前的结果；没有签名、验签失败时不保留更新按钮。
    fn check(&self, manual: bool) {
        if *self.stop.borrow() {
            return;
        }
        let status = self.hub.borrow().clone();
        let before = status.state;
        if matches!(
            before,
            UpdateState::Downloading { .. } | UpdateState::Installing { .. }
        ) {
            return;
        }
        let channel = status.channel;
        self.set(UpdateState::Checking);
        let current = Version::parse(VERSION).expect("CARGO_PKG_VERSION is semver");
        let next = match install::check(
            &self.agent,
            self.repo,
            channel,
            &current,
            status.proxy.as_deref().unwrap_or_default(),
            manifest::PUBLIC_KEY,
        ) {
            Ok(found) => {
                match &found {
                    Some(r) => info!(version = r.version, "a new version is available"),
                    None => info!(channel = channel.code(), "Airhand is up to date"),
                }
                match found {
                    Some(release) => UpdateState::Available { release },
                    None => UpdateState::UpToDate,
                }
            }
            Err(problem) => {
                warn!(?problem, "checking for updates failed");
                let kept = !manual
                    && matches!(problem, UpdateProblem::Network { .. })
                    && matches!(
                        before,
                        UpdateState::Available { .. } | UpdateState::UpToDate
                    );
                if kept {
                    before
                } else {
                    UpdateState::Failed {
                        problem,
                        release: None,
                    }
                }
            }
        };
        // 检查途中切换来源时，连错误也不能覆盖新来源的状态。新检查已经排队。
        self.hub.send_if_modified(|s| {
            if s.channel != channel || s.proxy != status.proxy {
                return false;
            }
            s.state = next;
            true
        });
    }

    fn prepare_installer(&mut self, release: &Release) -> Result<install::Download, UpdateProblem> {
        if let Some(file) = self.declined.take().and_then(|d| d.reuse(&release.asset)) {
            return Ok(file);
        }
        info!(version = release.version, "downloading the update");
        let mut shown = (0u64, Instant::now());
        let progress = |received: u64, total: u64| {
            // 托盘菜单每次都要重建：百分之一以上、隔 300 毫秒以上才更新
            let step = (total / 100).max(256 * 1024);
            if received < total
                && (received < shown.0 + step || shown.1.elapsed() < Duration::from_millis(300))
            {
                return;
            }
            shown = (received, Instant::now());
            self.set(UpdateState::Downloading {
                release: release.clone(),
                received,
                total,
            });
        };
        install::download(&self.agent, &self.cache_root, &release.asset, progress)
    }

    fn failed(&self, release: Release, problem: UpdateProblem) {
        warn!(?problem, "updating failed");
        self.set(UpdateState::Failed {
            problem,
            release: Some(release),
        });
    }

    fn install(&mut self, release: Release) {
        if *self.stop.borrow() {
            return;
        }
        // A queued check may have replaced or withdrawn the candidate. Compare
        // the full confirmation and claim the download in one watch write.
        if !self.hub.send_if_modified(|s| {
            if s.installable() != Some(&release) {
                return false;
            }
            s.state = UpdateState::Downloading {
                release: release.clone(),
                received: 0,
                total: release.asset.size,
            };
            true
        }) {
            return;
        }
        let file = match self.prepare_installer(&release) {
            Ok(f) => f,
            Err(p) => return self.failed(release, p),
        };
        // A blocking HTTP read may have completed after the app began quitting.
        if *self.stop.borrow() {
            file.discard();
            return;
        }
        info!(version = release.version, "installing the update");
        self.set(UpdateState::Installing {
            release: release.clone(),
        });
        match install::install(&self.target, &file) {
            Ok(install::Done::Restart) => {
                file.discard();
                info!("the new version is in place, restarting");
                (self.restart)();
            }
            // Windows：安装包停下这一份 Airhand、装好之后重新打开托盘，一般等不到这里；
            // 等到了（例如装的是别的地方的那一份）就当装好了，再查一次
            Ok(install::Done::InstallerExited) => {
                file.discard();
                info!("the installer finished");
                self.set(UpdateState::Checking);
                self.check(false);
            }
            Err(install::Failure::Inactive(p)) => {
                if p == UpdateProblem::Declined {
                    self.declined = Some(file);
                } else {
                    file.discard();
                }
                self.failed(release, p);
            }
            // Losing the process handle or a mounted image is not proof of
            // exit. Leave the committed package out of reuse and cache sweeps.
            Err(install::Failure::Untracked(p)) => self.failed(release, p),
        }
    }
}

#[cfg(test)]
mod tests;
