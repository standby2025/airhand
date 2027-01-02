//! Shared desktop update settings. Enable `runtime` for the update worker,
//! its status channel and platform installers.

use serde::{Deserialize, Serialize};

#[cfg(feature = "runtime")]
mod runtime;
#[cfg(feature = "runtime")]
pub use runtime::*;

/// Stable application ID for installed copies, OS integration and updates.
pub use airhand_paths::DESKTOP_ID as BUNDLE_ID;

/// 空字符串表示直连；其余只接受 HTTPS 前缀，不接受凭据、查询参数、片段、转义和相对路径。
/// 保留尾部一个斜杠，再直接拼上完整的 GitHub URL。和 Android 的 UpdateProxy 一致。
pub fn normalize_proxy(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return Some(String::new());
    }
    let rest = value.strip_prefix("https://")?;
    let authority = rest.split('/').next()?;
    if value.len() > 512
        || authority.is_empty()
        || authority.ends_with(':')
        || !rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-:[]/_~".contains(&b))
        || rest.split('/').any(|part| matches!(part, "." | ".."))
    {
        return None;
    }
    let url = url::Url::parse(value).ok()?;
    if !url.has_host() || url.port() == Some(0) || url.path().contains([':', '[', ']']) {
        return None;
    }
    let prefix = format!("{}/", value.trim_end_matches('/'));
    (prefix.len() <= 512).then_some(prefix)
}

/// 更新通道
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Channel {
    /// 只升级到正式版（默认）
    #[default]
    Stable,
    /// 也升级到预发布版（`-rc.N`）
    Prerelease,
}

impl Channel {
    /// 配置文件里的写法（`update_channel`）
    pub fn code(self) -> &'static str {
        match self {
            Channel::Stable => "stable",
            Channel::Prerelease => "prerelease",
        }
    }

    /// [`Channel::code`] 反过来，认不出来时为 `None`
    pub fn from_code(code: &str) -> Option<Channel> {
        match code.trim() {
            "stable" => Some(Channel::Stable),
            "prerelease" => Some(Channel::Prerelease),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_codes() {
        for c in [Channel::Stable, Channel::Prerelease] {
            assert_eq!(Channel::from_code(c.code()), Some(c));
        }
        assert_eq!(Channel::from_code("beta"), None);
        assert_eq!(Channel::default(), Channel::Stable);
    }

    #[test]
    fn proxy_prefixes() {
        assert_eq!(normalize_proxy("").as_deref(), Some(""));
        assert_eq!(
            normalize_proxy(" https://gh-proxy.org/// ").as_deref(),
            Some("https://gh-proxy.org/")
        );
        assert_eq!(
            normalize_proxy("https://mirror.example:8443/gh").as_deref(),
            Some("https://mirror.example:8443/gh/")
        );
        for bad in [
            "http://mirror.org",
            "file:///tmp",
            "https:///github.com",
            "https://a@b.org",
            "https://a:b@b.org",
            "https://b.org?q",
            "https://a.org/#",
            "https://a.org/%2e",
            "https://b.org/../a",
            "https://b.org:0",
            "https://b.org:65536",
            "https://a.org\\b",
            "https://a.org/\nb",
            &format!("https://a.org/{}", "x".repeat(512)),
        ] {
            assert_eq!(normalize_proxy(bad), None, "{bad:?}");
        }
    }
}
