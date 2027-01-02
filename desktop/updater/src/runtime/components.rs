//! Third-party releases have no Airhand signature. A download mirror must
//! never be the authority for both an executable and its digest.
use super::{Channel, GhRelease, install, parse_digest};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Vdd,
    Usbip,
    Conpty,
}

impl Kind {
    pub const ALL: [Self; 3] = [Self::Vdd, Self::Usbip, Self::Conpty];

    pub fn repo(self) -> &'static str {
        match self {
            Self::Vdd => "VirtualDrivers/Virtual-Display-Driver",
            Self::Usbip => "vadimgrn/usbip-win2",
            Self::Conpty => "microsoft/terminal",
        }
    }

    // Reviewed releases can also be checked on networks where only the
    // mirror is reachable. New releases require metadata direct from GitHub.
    fn pins(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Vdd => &[
                (
                    "26.12.3",
                    "9238068c6288e05445381e7bfb111d71e1a554d44f5f9293d5156d181c83c066",
                ),
                (
                    "26.12.2",
                    "cbd79708437d8b431343f602e48cc80806f6d0238930adaa5e0f5ca26c2f18ce",
                ),
                (
                    "25.7.23",
                    "e24210692b442b39af763536330ce78b423f19342b7a7792c26de3944e418b3a",
                ),
            ],
            Self::Usbip => &[
                (
                    "0.9.8.1",
                    "38cad6d4432b52d5bb9409d9ad03b72fdffc4ada4cd3a48fbeca1a2752a8518a",
                ),
                (
                    "0.9.8.0",
                    "81f426741f7ee2ed991febe24a22daca8400b6ae2f171054e3fb404897e15d39",
                ),
                (
                    "0.9.7.8",
                    "44451fe06f4186125c2a5ecd25b099c5560a61a60b1e56f5a0758e77a60afa44",
                ),
                (
                    "0.9.7.7",
                    "51620fa5f9f8be5932bc9d786deee557ce06d5407a99cab490dcfac71f185fea",
                ),
                (
                    "0.9.7.5",
                    "6f429dd47cfe371dbd275ced5fc512494918683b07853cbdf2d8c25e4274fd74",
                ),
            ],
            Self::Conpty => &[
                (
                    "1.25.261221001",
                    "96fed34fb8bc8b48eca8b092ca5a11ea39235938ad92827490a108877dcff237",
                ),
                (
                    "1.25.261218001",
                    "f0e5278a08569c35e7dc132d8f49b25b2e12cd943098c5dc94415f48b5242036",
                ),
                (
                    "1.25.261109001",
                    "2d4f846e9b59ab85977d4d15022c696b36e5400f6320608be1c75d3d0195fee7",
                ),
                (
                    "1.25.260930003",
                    "6d6f8b008c655d814c498d8205d4012dcd4d0b6dfc1096461d0a185d1e3caf03",
                ),
                (
                    "1.24.261001001",
                    "eceaafe3bdcc85e95d18666eb647e0b8e7e00af45dbcad7034cdc61c4a29fe74",
                ),
            ],
        }
    }

    /// Some VDD tags do not match DriverVer in their signed INF. In
    /// particular, truncating .88 and .103 would conflate two releases.
    pub fn installed_version(self, available: &str) -> &str {
        match (self, available) {
            (Self::Vdd, "26.12.3") => "26.12.3.103",
            (Self::Vdd, "26.12.2") => "26.12.3.88",
            (Self::Vdd, "25.7.23") => "11.30.4.434",
            _ => available,
        }
    }

    pub fn compare(self, available: &str, installed: &str) -> Option<Ordering> {
        let mut local = numbers(installed)?;
        if self == Self::Vdd && local.len() == 3 {
            // A three-part local value is a release tag, not DriverVer.
            return Some(numbers(available)?.cmp(&local));
        }
        let target = numbers(self.installed_version(available))?;
        if self == Self::Vdd && target.len() == 3 {
            local.truncate(3);
        }
        Some(target.cmp(&local))
    }
}

fn numbers(s: &str) -> Option<Vec<u32>> {
    if s.len() > 48 || !s.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    let parts = s
        .split('.')
        .map(str::parse)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    (3..=4).contains(&parts.len()).then_some(parts)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    kind: Kind,
    version: String,
    url: String,
    size: u64,
    sha256: [u8; 32],
}

impl Package {
    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn digest(&self) -> String {
        hex::encode(self.sha256)
    }

    fn pinned(&self) -> bool {
        self.kind.pins().contains(&(self.version(), &self.digest()))
    }

    fn verify(&self, data: &[u8]) -> bool {
        data.len() as u64 == self.size && <[u8; 32]>::from(Sha256::digest(data)) == self.sha256
    }

    /// The URL and digest are private and only come from `packages`.
    pub fn download(&self, proxy: &str) -> Result<Vec<u8>, String> {
        let proxy = crate::normalize_proxy(proxy).ok_or("invalid proxy")?;
        let data = install::agent()
            .get(format!("{proxy}{}", self.url))
            .call()
            .map_err(|e| e.to_string())?
            .body_mut()
            .with_config()
            .limit(self.size)
            .read_to_vec()
            .map_err(|e| e.to_string())?;
        if !self.verify(&data) {
            return Err("component size or digest mismatch".into());
        }
        Ok(data)
    }
}

fn select(kind: Kind, r: GhRelease) -> Option<Package> {
    let tag = &r.tag_name;
    let release = tag
        .strip_prefix("v.")
        .or_else(|| tag.strip_prefix('v'))
        .unwrap_or(tag);
    if r.draft || r.prerelease || numbers(release).is_none() {
        return None;
    }
    let mut candidates = r.assets.into_iter().filter_map(|a| {
        let name = &a.name;
        let version = match kind {
            Kind::Vdd if name == "VirtualDisplayDriver-x64.Driver.Only.zip" => release,
            // This one older archive is named x86 but contains NTamd64.
            // Never generalize this exception to other releases or bytes.
            Kind::Vdd
                if release == "25.7.23" && name == "VirtualDisplayDriver-x86.Driver.Only.zip" =>
            {
                release
            }
            Kind::Usbip if name == &format!("USBip-{release}-x64.exe") => release,
            Kind::Usbip if release == "0.9.7.5" && name == "USBip-0.9.7.5-x64-release.exe" => {
                release
            }
            // Microsoft's NuGet version differs from the Terminal release tag.
            Kind::Conpty => name
                .strip_prefix("Microsoft.Windows.Console.ConPTY.")?
                .strip_suffix(".nupkg")?,
            _ => return None,
        };
        let url = format!(
            "https://github.com/{}/releases/download/{tag}/{name}",
            kind.repo()
        );
        let max = if kind == Kind::Usbip {
            80 << 20
        } else {
            12 << 20
        };
        if a.browser_download_url != url
            || !(1..=max).contains(&a.size)
            || numbers(version).is_none()
        {
            return None;
        }
        let package = Package {
            kind,
            url,
            size: a.size,
            version: version.to_owned(),
            sha256: parse_digest(a.digest.as_deref()?)?,
        };
        if (name.contains("-x86.") || name.ends_with("-release.exe")) && !package.pinned() {
            return None;
        }
        Some(package)
    });
    let candidate = candidates.next()?;
    candidates.next().is_none().then_some(candidate)
}

fn candidates(kind: Kind, releases: Vec<GhRelease>) -> Vec<Package> {
    let mut list: Vec<_> = releases
        .into_iter()
        .filter_map(|r| select(kind, r))
        .collect();
    list.sort_by_cached_key(|p| std::cmp::Reverse(numbers(p.version())));
    list.dedup_by(|a, b| numbers(a.version()) == numbers(b.version()));
    list
}

fn verified(mirror: Vec<Package>, direct: &[Package]) -> Vec<Package> {
    mirror
        .into_iter()
        .filter(|p| p.pinned() || direct.contains(p))
        .collect()
}

fn recent<'a>(list: &'a [Package], installed: Option<&str>) -> impl Iterator<Item = &'a Package> {
    list.iter().enumerate().filter_map(move |(i, p)| {
        (i < 5
            || installed.is_some_and(|v| p.kind.compare(p.version(), v) == Some(Ordering::Equal)))
        .then_some(p)
    })
}

/// Offer five recent releases plus the installed build, if still available
/// on the first page. The elevated helper repeats the same selection.
pub fn packages(kind: Kind, proxy: &str, installed: Option<&str>) -> Result<Vec<Package>, String> {
    let proxy = crate::normalize_proxy(proxy).ok_or("invalid proxy")?;
    let agent = install::agent();
    let query = |prefix: &str| -> Result<_, String> {
        // The updater's history endpoint (30 releases), not /latest.
        // `select` always rejects drafts and prereleases.
        let history = install::releases(&agent, kind.repo(), Channel::Prerelease, prefix)?;
        Ok(candidates(kind, history))
    };
    let mut list = query(&proxy)?;
    if !proxy.is_empty() && recent(&list, installed).any(|p| !p.pinned()) {
        // A partial mirror or a blocked GitHub API must not hide packages
        // that can be verified independently.
        list = verified(list, &query("").unwrap_or_default());
    }
    if list.is_empty() {
        return Err("no compatible, verified release".into());
    }
    Ok(recent(&list, installed).cloned().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::GhAsset;

    fn release(kind: Kind, tag: &str, name: &str) -> GhRelease {
        GhRelease {
            tag_name: tag.into(),
            draft: false,
            prerelease: false,
            html_url: String::new(),
            assets: vec![GhAsset {
                name: name.into(),
                size: 3,
                browser_download_url: format!(
                    "https://github.com/{}/releases/download/{tag}/{name}",
                    kind.repo()
                ),
                digest: Some(format!("sha256:{}", kind.pins()[0].1)),
            }],
        }
    }

    #[test]
    fn uses_the_package_version_and_only_the_intended_asset() {
        for (kind, tag, name) in [
            (
                Kind::Vdd,
                "26.12.3",
                "VirtualDisplayDriver-x64.Driver.Only.zip",
            ),
            (Kind::Usbip, "v.0.9.8.1", "USBip-0.9.8.1-x64.exe"),
            (
                Kind::Conpty,
                "v1.25.3551.0",
                "Microsoft.Windows.Console.ConPTY.1.25.261221001.nupkg",
            ),
        ] {
            let make = || release(kind, tag, name);
            let package = select(kind, make()).unwrap();
            assert!(package.pinned());
            assert!(!package.verify(b"bad"));
            let mut bad = make();
            bad.assets[0].browser_download_url.push_str("?different");
            assert!(select(kind, bad).is_none());
            let mut bad = make();
            bad.assets[0].digest = None;
            assert!(select(kind, bad).is_none());
            let mut bad = make();
            bad.assets[0].size = u64::MAX;
            assert!(select(kind, bad).is_none());
            let mut bad = make();
            bad.prerelease = true;
            assert!(select(kind, bad).is_none());
        }
        assert!(
            select(
                Kind::Usbip,
                release(Kind::Usbip, "v.0.9.8.1", "USBip-0.9.8.1-arm64.exe")
            )
            .is_none()
        );
        assert!(
            select(
                Kind::Vdd,
                release(
                    Kind::Vdd,
                    "../a",
                    "VirtualDisplayDriver-x64.Driver.Only.zip"
                )
            )
            .is_none()
        );
    }

    #[test]
    fn compares_numeric_not_lexical_versions() {
        assert_eq!(
            Kind::Vdd.compare("26.12.2", "26.12.2"),
            Some(Ordering::Equal)
        );
        assert_eq!(
            Kind::Vdd.compare("26.12.3", "26.12.3.103"),
            Some(Ordering::Equal)
        );
        assert_eq!(
            Kind::Usbip.compare("0.10.0.0", "0.9.8.1"),
            Some(Ordering::Greater)
        );
        assert_eq!(
            Kind::Conpty.compare("1.25.261221001", "1.26.1"),
            Some(Ordering::Less)
        );
        assert_eq!(Kind::Usbip.compare("0.9.8.1", "unknown"), None);
        assert_eq!(
            Kind::Vdd.compare("26.12.2", "26.12.3.88"),
            Some(Ordering::Equal)
        );
        assert_eq!(
            Kind::Vdd.compare("26.12.3", "26.12.3.88"),
            Some(Ordering::Greater)
        );
        assert_eq!(
            Kind::Vdd.compare("26.12.2", "26.12.3.103"),
            Some(Ordering::Less)
        );
        assert_eq!(
            Kind::Vdd.compare("25.7.23", "11.30.4.434"),
            Some(Ordering::Equal)
        );
    }

    #[test]
    fn history_is_stable_unique_and_verified_per_asset() {
        let kind = Kind::Usbip;
        let make = |v: &str| release(kind, &format!("v.{v}"), &format!("USBip-{v}-x64.exe"));
        let mut preview = make("0.11.0.0");
        preview.prerelease = true;
        let list = candidates(
            kind,
            vec![make("0.9.8.1"), preview, make("0.10.0.0"), make("0.9.8.1")],
        );
        assert_eq!(
            list.iter().map(Package::version).collect::<Vec<_>>(),
            ["0.10.0.0", "0.9.8.1"]
        );
        assert_eq!(verified(list.clone(), &[]), list[1..]);
        assert_eq!(verified(list.clone(), &list[..1]), list);
        let mut wrong = list.clone();
        wrong[0].sha256 = [1; 32];
        assert_eq!(verified(wrong, &list), list[1..]);
    }

    #[test]
    fn an_older_installed_version_remains_available_for_reinstall() {
        let kind = Kind::Usbip;
        let list = candidates(
            kind,
            (1..=9)
                .map(|n| {
                    release(
                        kind,
                        &format!("v.0.9.8.{n}"),
                        &format!("USBip-0.9.8.{n}-x64.exe"),
                    )
                })
                .collect(),
        );
        assert_eq!(recent(&list, None).count(), 5);
        assert_eq!(recent(&list, Some("0.9.8.6")).count(), 5);
        assert_eq!(
            recent(&list, Some("0.9.8.2"))
                .map(Package::version)
                .collect::<Vec<_>>(),
            [
                "0.9.8.9", "0.9.8.8", "0.9.8.7", "0.9.8.6", "0.9.8.5", "0.9.8.2"
            ]
        );
    }

    #[test]
    fn legacy_vdd_requires_the_exact_reviewed_archive() {
        let name = "VirtualDisplayDriver-x86.Driver.Only.zip";
        let mut old = release(Kind::Vdd, "25.7.23", name);
        assert!(select(Kind::Vdd, release(Kind::Vdd, "25.7.23", name)).is_none());
        old.assets[0].digest = Some(format!("sha256:{}", Kind::Vdd.pins()[2].1));
        assert!(select(Kind::Vdd, old).is_some());
        assert!(select(Kind::Vdd, release(Kind::Vdd, "26.12.3", name)).is_none());
    }

    #[test]
    #[ignore = "uses GitHub; verifies downloads in memory only"]
    fn upstream_artifacts() {
        for kind in Kind::ALL {
            for package in packages(kind, "", None).unwrap() {
                println!("{kind:?} {}", package.version());
                package.download("").unwrap();
            }
        }
    }
}
