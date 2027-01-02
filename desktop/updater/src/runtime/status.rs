//! In-process state shared by the update worker and its subscribers.

use crate::Channel;

pub type StatusHub = tokio::sync::watch::Sender<UpdateStatus>;

/// 找到的新版本
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// 版本号（`0.4.2`、`0.4.2-rc.1`）
    pub version: String,
    /// 是预发布版
    pub prerelease: bool,
    /// 发布页面（更新说明、手动下载）
    pub page: String,
    /// 本平台的安装包
    pub asset: Asset,
}

/// 发布里的一个文件
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// 签名清单里的 SHA-256。未配置公钥、直连时用 GitHub 的 `digest` 或 [`Asset::sums`]
    pub sha256: Option<[u8; 32]>,
    /// 同一个发布里的 SHA256SUMS.txt
    pub sums: Option<String>,
}

/// 更新的状态（托盘菜单、控制台显示）
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum UpdateState {
    /// 还没检查过
    #[default]
    Idle,
    Checking,
    /// 已经是最新的
    UpToDate,
    Available {
        release: Release,
    },
    Downloading {
        release: Release,
        received: u64,
        total: u64,
    },
    /// 安装包在运行（Windows），或者正在换新版本（macOS、Linux）
    Installing {
        release: Release,
    },
    /// 检查、下载或者安装失败了。`release`：已经找到的新版本（重试就是再装一次）
    Failed {
        problem: UpdateProblem,
        release: Option<Release>,
    },
}

impl UpdateState {
    /// 找到了的新版本
    pub fn release(&self) -> Option<&Release> {
        match self {
            UpdateState::Available { release }
            | UpdateState::Downloading { release, .. }
            | UpdateState::Installing { release } => Some(release),
            UpdateState::Failed { release, .. } => release.as_ref(),
            UpdateState::Idle | UpdateState::Checking | UpdateState::UpToDate => None,
        }
    }

    /// 正在检查、下载或者安装
    pub fn busy(&self) -> bool {
        matches!(
            self,
            UpdateState::Checking
                | UpdateState::Downloading { .. }
                | UpdateState::Installing { .. }
        )
    }
}

/// 为什么没能更新，界面按语言显示
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateProblem {
    /// 连不上 GitHub、GitHub 回答了错误（`detail`：技术信息，英文）
    Network { detail: String },
    /// 没有发布者的签名清单、签名无效或内容不匹配
    Manifest,
    /// 下载下来的文件和发布时记下的校验值对不上（或者没有校验值）：不装
    Corrupted,
    /// 用户在系统的提示里没有允许（Windows 的用户账户控制、Linux 的管理员密码）
    Declined,
    /// 没有权限换掉现在的 Airhand（macOS：放在了普通用户写不了的地方）
    NoPermission,
    /// 安装失败（`detail`：技术信息，英文）
    Install { detail: String },
}

/// 托盘菜单、控制台通过 [`StatusHub`] 订阅的更新状态
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateStatus {
    /// 这个构建有更新源。没有时托盘和控制台里都没有更新的选项
    pub enabled: bool,
    /// 现在的版本
    pub current: String,
    pub channel: Channel,
    /// None：没有更新公钥，不提供加速选项；空串：GitHub 直连；否则为规范化的 HTTPS 前缀。
    pub proxy: Option<String>,
    /// 自动检查更新
    pub auto_check: bool,
    /// 这一份 Airhand 能自己装新版本；不能的话"更新"打开发布页面
    pub can_install: bool,
    pub state: UpdateState,
}

impl UpdateStatus {
    /// The only release a user can authorize for installation right now.
    /// Busy states still expose a release for display, not for another install.
    pub fn installable(&self) -> Option<&Release> {
        if !self.enabled || !self.can_install {
            return None;
        }
        match &self.state {
            UpdateState::Available { release } => Some(release),
            UpdateState::Failed { problem, release } if *problem != UpdateProblem::NoPermission => {
                release.as_ref()
            }
            _ => None,
        }
    }
}
