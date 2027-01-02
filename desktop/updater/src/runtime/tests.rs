use super::*;

const REPO: &str = "sqlpxc/airhand";
const SUFFIX: &str = "windows-x64-setup.exe";

pub(super) fn temp_cache() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    // macOS may put the synthetic fixture under the /var -> /private/var link.
    #[cfg(unix)]
    let cache = temp.path().canonicalize().unwrap().join("cache");
    // Windows canonicalize returns a verbatim path: Path::join would remove
    // the `..` in the path rejection test before the updater sees it.
    #[cfg(windows)]
    let cache = temp.path().join("cache");
    (temp, cache)
}

fn release(tag: &str, prerelease: bool, with_asset: bool) -> GhRelease {
    let v = tag.trim_start_matches('v');
    let mut assets = vec![GhAsset {
        name: "SHA256SUMS.txt".into(),
        browser_download_url: format!(
            "https://github.com/{REPO}/releases/download/{tag}/SHA256SUMS.txt"
        ),
        size: 100,
        digest: None,
    }];
    if with_asset {
        assets.push(GhAsset {
            name: format!("Airhand_{v}_{SUFFIX}"),
            browser_download_url: format!(
                "https://github.com/{REPO}/releases/download/{tag}/Airhand_{v}_{SUFFIX}"
            ),
            size: 4_000_000,
            digest: Some(format!("sha256:{}", "AB".repeat(32))),
        });
    }
    GhRelease {
        tag_name: tag.into(),
        draft: false,
        prerelease,
        html_url: format!("https://github.com/{REPO}/releases/tag/{tag}"),
        assets,
    }
}

fn list() -> Vec<GhRelease> {
    vec![
        release("v0.4.1-rc.4", true, true),
        release("v0.4.1-rc.10", true, true),
        release("v0.4.0", false, true),
        release("v0.4.0-rc.5", true, true),
        release("v0.3.1", false, true),
    ]
}

fn picked(list: Vec<GhRelease>, channel: Channel, current: &str) -> Option<String> {
    pick(
        list,
        channel,
        &Version::parse(current).unwrap(),
        REPO,
        SUFFIX,
    )
    .map(|r| r.version)
}

#[test]
fn stable_channel_only_takes_releases() {
    assert_eq!(
        picked(list(), Channel::Stable, "0.3.1"),
        Some("0.4.0".into())
    );
    assert_eq!(picked(list(), Channel::Stable, "0.4.0"), None);
    // 装着预发布版、换回了正式版：不降级，等新的正式版
    assert_eq!(picked(list(), Channel::Stable, "0.4.1-rc.4"), None);
}

#[test]
fn prerelease_channel_takes_the_newest() {
    // rc.10 比 rc.4 新（按数字比，不按字符串）
    assert_eq!(
        picked(list(), Channel::Prerelease, "0.4.0"),
        Some("0.4.1-rc.10".into())
    );
    assert_eq!(picked(list(), Channel::Prerelease, "0.4.1-rc.10"), None);
    // 正式版比同一版本的 rc 新
    let mut l = list();
    l.push(release("v0.4.1", false, true));
    assert_eq!(
        picked(l, Channel::Prerelease, "0.4.1-rc.10"),
        Some("0.4.1".into())
    );
}

#[test]
fn skips_drafts_odd_tags_and_releases_without_the_installer() {
    let mut draft = release("v0.5.0", false, true);
    draft.draft = true;
    // 版本号带 -rc 却没标成 Pre-release 的也算预发布
    let unmarked = release("v0.4.2-rc.1", false, true);
    let l = vec![
        draft,
        unmarked,
        release("nightly", false, true),
        release("v0.4.3", false, false),
        release("v0.4.1", false, true),
    ];
    assert_eq!(picked(l, Channel::Stable, "0.4.0"), Some("0.4.1".into()));
}

#[test]
fn asset_must_come_from_the_repo() {
    let mut r = release("v0.4.1", false, true);
    r.assets[1].browser_download_url = "https://example.com/Airhand.exe".into();
    assert_eq!(picked(vec![r], Channel::Stable, "0.4.0"), None);
}

#[test]
fn picked_release_details() {
    let r = pick(
        vec![release("v0.4.1", false, true)],
        Channel::Stable,
        &Version::parse("0.4.0").unwrap(),
        REPO,
        SUFFIX,
    )
    .unwrap();
    assert!(!r.prerelease);
    assert_eq!(
        r.page,
        format!("https://github.com/{REPO}/releases/tag/v0.4.1")
    );
    assert_eq!(r.asset.name, "Airhand_0.4.1_windows-x64-setup.exe");
    assert_eq!(r.asset.size, 4_000_000);
    assert_eq!(r.asset.sha256, Some([0xab; 32]));
    assert!(r.asset.sums.unwrap().ends_with("/v0.4.1/SHA256SUMS.txt"));
}

#[test]
fn github_json() {
    // GitHub API 的回答（截取）
    let json = r#"[{"tag_name":"v0.4.1-rc.4","draft":false,"prerelease":true,
            "html_url":"https://github.com/sqlpxc/airhand/releases/tag/v0.4.1-rc.4","published_at":"2026-11-28T10:09:12Z",
            "assets":[{"name":"Airhand_0.4.1-rc.4_windows-x64-setup.exe","size":4331010,
            "digest":"sha256:eb9901c6be1e4a137095007aeeeb9d3d52a24fd02f3a6c13054db6291d13e714",
            "browser_download_url":"https://github.com/sqlpxc/airhand/releases/download/v0.4.1-rc.4/Airhand_0.4.1-rc.4_windows-x64-setup.exe"}]}]"#;
    let list: Vec<GhRelease> = serde_json::from_str(json).unwrap();
    let r = pick(
        list,
        Channel::Prerelease,
        &Version::parse("0.4.0").unwrap(),
        REPO,
        SUFFIX,
    )
    .unwrap();
    assert_eq!(r.version, "0.4.1-rc.4");
    assert!(r.prerelease);
    assert_eq!(r.asset.sha256.unwrap()[..2], [0xeb, 0x99]);
}

#[test]
fn sums_file() {
    let sums = format!(
        "{}  Airhand_0.4.1_android.apk\n{}  Airhand_0.4.1_windows-x64-setup.exe\n",
        "11".repeat(32),
        "CD".repeat(32)
    );
    assert_eq!(
        sum_of(&sums, "Airhand_0.4.1_windows-x64-setup.exe"),
        Some([0xcd; 32])
    );
    assert_eq!(sum_of(&sums, "Airhand_0.4.1_linux-x64.deb"), None);
    // sha256sum -b 的写法
    assert_eq!(
        sum_of(&format!("{} *a.deb", "22".repeat(32)), "a.deb"),
        Some([0x22; 32])
    );
}

#[test]
fn digest_requires_a_complete_sha256() {
    let hash = "aB".repeat(32);
    assert_eq!(parse_digest(&format!("sha256:{hash}")), Some([0xab; 32]));
    assert_eq!(parse_digest(&format!("sha1:{hash}")), None);
    assert_eq!(parse_sha256(&hash[2..]), None);
    assert_eq!(parse_sha256(&format!("{hash}00")), None);
    assert_eq!(parse_sha256(&format!("zz{}", &hash[2..])), None);
}

#[test]
fn repo_names() {
    assert!(repo_is_valid("sqlpxc/airhand"));
    assert!(repo_is_valid("a-b_c/d.e"));
    for bad in [
        "", "airhand", "/airhand", "sqlpxc/", "a/b/c", "a/b?c", "a b/c",
    ] {
        assert!(!repo_is_valid(bad), "{bad}");
    }
}

#[test]
fn channel_ipc_uses_config_codes() {
    for channel in [Channel::Stable, Channel::Prerelease] {
        let json = serde_json::to_string(&channel).unwrap();
        assert_eq!(json, format!("\"{}\"", channel.code()));
        assert_eq!(serde_json::from_str::<Channel>(&json).unwrap(), channel);
    }
}

#[test]
fn initial_status_and_auto_check_notifications() {
    let proxy = "https://mirror.example/";
    let status = initial(&Target::Manual, Channel::Prerelease, proxy, true);
    assert_eq!(status.enabled, super::REPO.is_some());
    assert_eq!(status.current, env!("CARGO_PKG_VERSION"));
    assert_eq!(status.channel, Channel::Prerelease);
    assert_eq!(status.proxy.as_deref(), manifest::PUBLIC_KEY.map(|_| proxy));
    assert!(status.auto_check);
    assert!(!status.can_install);
    assert_eq!(status.state, UpdateState::Idle);

    let (tx, rx) = mpsc::channel();
    let hub = StatusHub::new(status);
    let mut updates = hub.subscribe();
    let updater = Updater {
        tx,
        hub,
        stopping: watch::channel(false).0,
    };
    updater.set_auto_check(false);
    assert!(updates.has_changed().unwrap());
    assert!(!updates.borrow_and_update().auto_check);
    assert!(matches!(rx.try_recv(), Ok(Cmd::Auto)));
    updater.set_auto_check(false);
    assert!(!updates.has_changed().unwrap());
    assert!(rx.try_recv().is_err());
}

#[test]
fn proxy_switch_clears_the_old_retry_and_respects_manual_checks() {
    let (tx, rx) = mpsc::channel();
    let hub = StatusHub::new(UpdateStatus {
        proxy: Some(String::new()),
        ..Default::default()
    });
    let updater = Updater {
        tx,
        hub: hub.clone(),
        stopping: watch::channel(false).0,
    };
    let proxy = "https://example.org/".to_string();
    updater.set_source(None, Some(proxy.clone()));
    assert_eq!(hub.borrow().proxy.as_ref(), Some(&proxy));
    assert!(rx.try_recv().is_err()); // 从未查过，且关闭了自动检查
    let release = pick(
        vec![release("v1.2.3", false, true)],
        Channel::Stable,
        &Version::parse("1.0.0").unwrap(),
        REPO,
        SUFFIX,
    )
    .unwrap();
    hub.send_modify(|s| {
        s.state = UpdateState::Failed {
            problem: UpdateProblem::Network {
                detail: "interrupted".into(),
            },
            release: Some(release.clone()),
        }
    });
    updater.set_source(None, Some(String::new()));
    assert_eq!(hub.borrow().state, UpdateState::Checking);
    assert!(matches!(rx.try_recv(), Ok(Cmd::Check { .. })));
    hub.send_modify(|s| {
        s.state = UpdateState::Downloading {
            release,
            received: 0,
            total: 3,
        }
    });
    updater.set_source(None, Some(proxy));
    assert_eq!(hub.borrow().proxy.as_deref(), Some(""));
    assert!(rx.try_recv().is_err());
}

// Node 发布脚本签出的样例，和 Android 共用。生产构建只认编译进去的公钥。
const FIXTURE: &str = include_str!("../../../../.github/scripts/test-update.json");

#[test]
fn signed_update_through_proxy() {
    use ureq::http::{Request, Response};
    use ureq::middleware::MiddlewareNext;

    let (_temp, cache) = temp_cache();
    let fixture: serde_json::Value = serde_json::from_str(FIXTURE).unwrap();
    let key = fixture["key"].as_str().unwrap();
    let proxy = "https://mirror.example/gh/";
    let current = Version::parse("1.2.2").unwrap();
    let name = format!("Airhand_1.2.3_{ASSET_SUFFIX}");
    let base = format!("https://github.com/{REPO}/releases");
    let api = format!("{proxy}https://api.github.com/repos/{REPO}/releases");
    let manifest = format!("{proxy}{base}/download/v1.2.3/Airhand-update.json");
    let download = format!("{proxy}{base}/download/v1.2.3/{name}");
    let hint = serde_json::json!({
        "tag_name":"v1.2.3", "html_url": format!("{base}/tag/other"),
        "assets": [{
            "name": name, "browser_download_url": format!("{base}/download/v1.2.3/wrong"),
            "size": 999, "digest": format!("sha256:{}", "aa".repeat(32)),
        }]
    });
    let (tx, rx) = mpsc::channel();
    let agent = ureq::Agent::config_builder()
        .middleware(move |req: Request<ureq::SendBody>, _: MiddlewareNext| {
            tx.send(req.uri().to_string()).unwrap();
            let body = match req.uri().path() {
                p if p.ends_with("/latest") => hint.to_string(),
                p if p.ends_with("/releases") => format!("[{hint}]"),
                p if p.ends_with("/Airhand-update.json") => FIXTURE.to_owned(),
                p if p.ends_with(ASSET_SUFFIX) => "abc".to_owned(),
                p => panic!("unexpected request: {p}"),
            };
            Ok(Response::new(ureq::Body::builder().data(body)))
        })
        .build()
        .new_agent();
    for (channel, query) in [
        (Channel::Stable, "/latest"),
        (Channel::Prerelease, "?per_page=30"),
    ] {
        let r = install::check(&agent, REPO, channel, &current, proxy, Some(key))
            .unwrap()
            .unwrap();
        assert_eq!(r.page, format!("{base}/tag/v1.2.3"));
        assert_eq!(r.asset.name, name);
        assert_eq!(r.asset.size, 3);
        assert_eq!(r.asset.url, download);
        assert_eq!(r.asset.sums, None);
        let file = install::download(&agent, &cache, &r.asset, |_, _| {}).unwrap();
        assert!(file.path().starts_with(cache.join("updates")));
        file.discard();
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            [format!("{api}{query}"), manifest.clone(), download.clone()]
        );
    }
    // 没有公钥不能请求加速源；错误公钥无论直连还是加速都不回退到 API 里的摘要。
    assert_eq!(
        install::check(&agent, REPO, Channel::Stable, &current, proxy, None),
        Err(UpdateProblem::Manifest)
    );
    assert!(rx.try_recv().is_err());
    for prefix in [proxy, ""] {
        assert_eq!(
            install::check(
                &agent,
                REPO,
                Channel::Stable,
                &current,
                prefix,
                Some("invalid")
            ),
            Err(UpdateProblem::Manifest)
        );
    }
}

#[test]
fn signed_manifest_rejects_tampering_and_substitution() {
    let fixture: serde_json::Value = serde_json::from_str(FIXTURE).unwrap();
    let key = fixture["key"].as_str().unwrap();
    let mut candidate = pick(
        vec![release("v1.2.3", false, true)],
        Channel::Stable,
        &Version::parse("1.0.0").unwrap(),
        REPO,
        SUFFIX,
    )
    .unwrap();
    let verify = |text: &str, repo: &str, r: &Release, suffix: &str| {
        manifest::verify(text, key, repo, r, suffix, "")
    };
    assert!(verify(FIXTURE, REPO, &candidate, SUFFIX).is_some());
    assert!(verify("{}", REPO, &candidate, SUFFIX).is_none());
    assert!(
        verify(
            &FIXTURE.replace("ba7816bf", "ff7816bf"),
            REPO,
            &candidate,
            SUFFIX
        )
        .is_none()
    );
    assert!(verify(FIXTURE, "other/airhand", &candidate, SUFFIX).is_none());
    assert!(verify(FIXTURE, REPO, &candidate, "unknown").is_none());
    candidate.prerelease = true;
    assert!(verify(FIXTURE, REPO, &candidate, SUFFIX).is_none());
    candidate.prerelease = false;
    candidate.version = "1.2.4".into();
    assert!(verify(FIXTURE, REPO, &candidate, SUFFIX).is_none());
}

#[test]
fn queued_install_only_claims_the_exact_confirmed_release() {
    use ureq::http::Request;
    use ureq::middleware::MiddlewareNext;

    let (_temp, cache_root) = temp_cache();
    let (tx, rx) = mpsc::channel();
    let hub = StatusHub::new(UpdateStatus {
        enabled: true,
        can_install: true,
        ..Default::default()
    });
    let updater = Updater {
        tx,
        hub: hub.clone(),
        stopping: watch::channel(false).0,
    };
    let mut worker = Worker {
        stop: updater.stopping.subscribe(),
        hub: hub.clone(),
        repo: REPO,
        target: Target::Decline,
        cache_root,
        restart: Box::new(|| unreachable!()),
        agent: ureq::Agent::config_builder()
            .middleware(|req: Request<ureq::SendBody>, _: MiddlewareNext| {
                panic!("stale confirmation made a request: {}", req.uri())
            })
            .build()
            .new_agent(),
        declined: None,
    };
    let expected = pick(
        vec![release("v1.2.3", false, true)],
        Channel::Stable,
        &Version::parse("1.0.0").unwrap(),
        REPO,
        SUFFIX,
    )
    .unwrap();
    let mut republished = expected.clone();
    republished.asset.sha256 = Some([42; 32]);
    let mut newer = expected.clone();
    newer.version = "1.2.4".into();
    for next in [
        UpdateState::Idle,
        UpdateState::Checking,
        UpdateState::UpToDate,
        UpdateState::Available { release: newer },
        UpdateState::Available {
            release: republished,
        },
        UpdateState::Failed {
            problem: UpdateProblem::Manifest,
            release: None,
        },
        UpdateState::Failed {
            problem: UpdateProblem::NoPermission,
            release: Some(expected.clone()),
        },
        UpdateState::Installing {
            release: expected.clone(),
        },
    ] {
        worker.set(UpdateState::Available {
            release: expected.clone(),
        });
        updater.install(expected.clone());
        // Simulate a check already ahead of the install command in the queue.
        worker.set(next.clone());
        let Cmd::Install(queued) = rx.try_recv().unwrap() else {
            panic!("expected an install command");
        };
        assert_eq!(queued, expected);
        worker.install(queued);
        assert_eq!(hub.borrow().state, next);
        // A stale menu click or dialog response is also rejected before queuing.
        updater.install(expected.clone());
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn retry_after_declining_install() {
    use sha2::{Digest, Sha256};
    use ureq::http::{Request, Response};
    use ureq::middleware::MiddlewareNext;

    // 用本地数据模拟发布，记录所有请求（包括 SHA256SUMS.txt）。
    let mut release = Release {
        version: "0.4.1".into(),
        prerelease: false,
        page: String::new(),
        asset: Asset {
            name: "setup".into(),
            url: "https://example.invalid/setup".into(),
            size: 3,
            sha256: None,
            sums: Some("https://example.invalid/SHA256SUMS.txt".into()),
        },
    };
    let (tx, requests) = mpsc::channel();
    let agent = ureq::Agent::config_builder()
        .middleware(move |req: Request<ureq::SendBody>, _: MiddlewareNext| {
            tx.send(()).unwrap();
            let data = match req.uri().path() {
                "/SHA256SUMS.txt" => format!("{:x}  setup", Sha256::digest(b"abc")),
                "/setup" | "/new" => "abc".to_owned(),
                path => panic!("unexpected request: {path}"),
            };
            Ok(Response::new(ureq::Body::builder().data(data)))
        })
        .build()
        .new_agent();
    let (_temp, cache_root) = temp_cache();
    let (stopping, stop) = watch::channel(false);
    let mut worker = Worker {
        stop,
        hub: StatusHub::new(UpdateStatus {
            enabled: true,
            can_install: true,
            ..Default::default()
        }),
        repo: REPO,
        target: Target::Decline,
        cache_root,
        restart: Box::new(|| unreachable!()),
        agent,
        declined: None,
    };
    let attempt = |w: &mut Worker, expected_requests| {
        let expected = w.hub.borrow().installable().unwrap().clone();
        w.install(expected);
        assert_eq!(requests.try_iter().count(), expected_requests);
        assert!(matches!(
            w.hub.borrow().state,
            UpdateState::Failed {
                problem: UpdateProblem::Declined,
                release: Some(_),
            }
        ));
        w.declined.as_ref().unwrap().path()
    };
    worker.set(UpdateState::Available {
        release: release.clone(),
    });
    let first = attempt(&mut worker, 2);
    assert_eq!(attempt(&mut worker, 0), first);

    // 换成同样大小的文件也要发现；文件不在了也重新下载。
    std::fs::write(&first, b"xyz").unwrap();
    let second = attempt(&mut worker, 2);
    assert!(!first.parent().unwrap().exists());
    std::fs::remove_file(&second).unwrap();
    let third = attempt(&mut worker, 2);
    assert!(!second.parent().unwrap().exists());

    // 重新检查找到了另一个安装包，不能用上一次的。
    release.asset.url = "https://example.invalid/new".into();
    release.asset.sha256 = Some(Sha256::digest(b"abc").into());
    worker.set(UpdateState::Available {
        release: release.clone(),
    });
    let new = attempt(&mut worker, 1);
    assert!(!third.parent().unwrap().exists());
    assert_eq!(attempt(&mut worker, 0), new);

    // 其它安装错误不保留重试用的文件。
    worker.target = Target::Manual;
    worker.install(release.clone());
    assert!(worker.declined.is_none());
    assert!(!new.parent().unwrap().exists());

    // Losing track of the installer must not cause removal or later reuse.
    worker.target = Target::Decline;
    let in_use = attempt(&mut worker, 1);
    worker.target = Target::Untracked;
    worker.install(release.clone());
    assert!(worker.declined.is_none());
    assert_eq!(std::fs::read(&in_use).unwrap(), b"abc");

    // A pending menu click must not launch another installer on exit, even
    // if another window still owns the updater. Only the declined file is ours.
    worker.target = Target::Decline;
    let declined = attempt(&mut worker, 1);
    let (tx, rx) = mpsc::channel();
    let updater = Updater {
        tx,
        hub: worker.hub.clone(),
        stopping,
    };
    updater.install(release);
    worker.target = Target::Untracked;
    updater.shutdown();
    updater.shutdown();
    worker.run(rx);
    assert!(updater.stopping.is_closed());
    assert!(!declined.parent().unwrap().exists());
    assert_eq!(std::fs::read(in_use).unwrap(), b"abc");
}

/// 真的问 GitHub、下载一个安装包并校验（要联网）
#[test]
#[ignore]
fn live() {
    let (_temp, cache) = temp_cache();
    let agent = install::agent();
    let old = Version::parse("0.3.0").unwrap();
    for channel in [Channel::Stable, Channel::Prerelease] {
        let list = install::releases(&agent, REPO, channel, "").unwrap();
        assert!(!list.is_empty(), "{channel:?}");
        let r = pick(list, channel, &old, REPO, ASSET_SUFFIX).unwrap();
        println!(
            "{channel:?}: {} {} {:?}",
            r.version,
            r.asset.url,
            r.asset.sha256.is_some()
        );
        assert_eq!(
            r.prerelease,
            !Version::parse(&r.version).unwrap().pre.is_empty()
        );
    }
    let list = install::releases(&agent, REPO, Channel::Prerelease, "").unwrap();
    let r = pick(list, Channel::Prerelease, &old, REPO, ASSET_SUFFIX).unwrap();
    let mut last = 0;
    let file = install::download(&agent, &cache, &r.asset, |got, total| {
        assert!(got >= last && got <= total);
        last = got;
    })
    .unwrap();
    assert_eq!(std::fs::metadata(file.path()).unwrap().len(), r.asset.size);
    // 没有 digest 时按 SHA256SUMS.txt 校验
    let mut by_sums = r.asset.clone();
    by_sums.sha256 = None;
    let again = install::download(&agent, &cache, &by_sums, |_, _| {}).unwrap();
    // 校验值对不上：不要
    let mut wrong = r.asset.clone();
    wrong.sha256 = Some([0; 32]);
    assert!(matches!(
        install::download(&agent, &cache, &wrong, |_, _| {}),
        Err(UpdateProblem::Corrupted)
    ));
    for f in [file, again] {
        f.discard();
    }
}
