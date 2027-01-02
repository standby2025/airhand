//! 控制端的会话策略。这里只做决定，不持有连接、定时器、设备记录或平台解码器。

use airhand_proto::handshake::{ExtensionPosition, ExtensionResolution};
use airhand_proto::session::{Codec, QualitySettings};
use serde::Serialize;

use super::ConnectOptions;
use crate::Problem;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Retry {
    Stop,
    /// 等这台被控端上线，或者服务器连接更新后重新登记。不要轮询。
    WhenOnline,
    After {
        delay_ms: u64,
        /// Pass this value back on the next attempt. Bridges do not own
        /// the retry budget or need to know about the backoff cap.
        failures: u32,
    },
}

/// `connect` 调用失败时给各界面的同一份决定。其他命令没有自动重试语义。
#[derive(Debug, Serialize)]
pub struct Failure {
    #[serde(flatten)]
    pub reason: Problem,
    pub recovery: Retry,
}

/// The UI may recreate the session from a saved device when the user
/// submits a pairing code. Never submit its (possibly revoked) relay token
/// with a new pairing attempt, and never automatically replay that code.
pub(super) fn resume_for_attempt(
    options: &ConnectOptions,
) -> Option<airhand_proto::signal::ResumeToken> {
    options.resume.filter(|_| options.pairing_code().is_none())
}

/// A revoked grant is different from an established session being kicked:
/// only an explicit open may retry once without the token, keeping the pin.
pub(super) fn retry_revoked(options: &ConnectOptions) -> bool {
    !options.automatic && resume_for_attempt(options).is_some()
}

/// Never wait on a relay event for an address. Automatic reconnects may
/// only retry a pinned host and must not resubmit a pairing attempt.
pub(super) fn on_lan_failure(options: &ConnectOptions) -> impl FnOnce(Problem) -> Failure + use<> {
    let retry = options.automatic
        && options.pairing_code().is_none()
        && options.host_key.as_ref().is_some_and(|k| !k.is_empty());
    let failures = options.failures;
    move |reason| {
        let recovery = if retry && matches!(reason, Problem::HostUnresponsive | Problem::HostEnded)
        {
            Retry::After {
                delay_ms: 1_000 << failures.min(3),
                failures: failures.saturating_add(1),
            }
        } else {
            Retry::Stop
        };
        Failure { reason, recovery }
    }
}

/// 不在异步任务中额外保留一份凭证或配对码。调用端只负责等通知、等定时器或让用户决定。
pub(super) fn on_failure(options: &ConnectOptions) -> impl FnOnce(Problem) -> Failure + use<> {
    let paired = options.resume.is_some();
    let pinned = options.host_key.as_ref().is_some_and(|key| !key.is_empty());
    let pairing = options.pairing_code().is_some();
    let (automatic, failures) = (options.automatic, options.failures);
    move |reason| {
        let recovery = match &reason {
            _ if pairing => Retry::Stop,
            Problem::HostOffline if paired => Retry::WhenOnline,
            // Initial relay loss before any contact with the host can be
            // retried briefly; never retry an unverified control code on timeout.
            Problem::NotConnected
            | Problem::ServerLost { .. }
            | Problem::ServerUnreachable { .. }
                if !automatic && failures < 2 =>
            {
                Retry::After {
                    delay_ms: 1_000 << failures,
                    failures: failures + 1,
                }
            }
            _ if automatic && paired && pinned && transient(&reason) => Retry::After {
                delay_ms: 1_000 << failures.min(3),
                failures: failures.saturating_add(1),
            },
            _ => Retry::Stop,
        };
        Failure { reason, recovery }
    }
}

/// 已建立的会话即使传输流意外结束（包括底层 I/O 错误）也能凭原身份重连。
/// 刚建立过连接，从新的失败预算开始。主动断开或被撤销则停止。
pub(super) fn after_close(reason: &Problem) -> Retry {
    if transient(reason) || matches!(reason, Problem::SessionEnded | Problem::Failed { .. }) {
        Retry::After {
            delay_ms: 1_000,
            failures: 0,
        }
    } else {
        Retry::Stop
    }
}

/// 只重试明确的网络故障。未知错误、拒绝、证书或身份错误都交给用户决定。
pub fn transient(problem: &Problem) -> bool {
    matches!(
        problem,
        Problem::NotConnected
            | Problem::ServerLost { .. }
            | Problem::ServerUnreachable { .. }
            | Problem::ServerTimeout
            | Problem::HostUnresponsive
            | Problem::HostEnded
    )
}

/// 握手前（`encoders = None`）按本机解码器重算能力，不信任存档中的掩码。
/// 收到 Hello 后只缩小选择，不重新启用已降级的视频层。RIV 视频层由被控端
/// 另行按实际的 RIV 后端与解码掩码求交集，不等同于普通视频编码器列表。
/// 返回是否需要更新本次会话的设置。
pub fn negotiate(
    settings: &mut QualitySettings,
    encoders: Option<&[Codec]>,
    decodes: impl FnOnce(Codec) -> bool,
    riv_decoders: impl FnOnce() -> u8,
) -> bool {
    let before = *settings;
    let codec = settings.codec;
    if !codec.is_known() || encoders.is_some_and(|list| !list.contains(&codec)) || !decodes(codec) {
        settings.codec = Codec::H264;
    }
    settings.riv_video_mask = match (settings.codec, encoders) {
        (Codec::Riv, None) => riv_decoders(),
        (Codec::Riv, Some(_)) if settings.riv_video_mask != 0 => {
            settings.riv_video_mask & riv_decoders()
        }
        _ => 0,
    };
    *settings != before
}

/// 同一会话的多路画面可能同时失败。带视频层的旧包不能让已切到无损的会话
/// 再降一级；连会话头都无法辨认时也不能据此断定无损解码失败。
pub fn matches_stage(settings: &QualitySettings, riv_hybrid: Option<bool>) -> bool {
    settings.codec != Codec::Riv
        || if settings.riv_video_mask != 0 {
            riv_hybrid != Some(false)
        } else {
            riv_hybrid == Some(false)
        }
}

/// 只改本次会话。异步解码失败通知先用 [`matches_stage`] 核对阶段。
pub fn fallback(settings: &mut QualitySettings, failed: Codec) -> bool {
    if settings.codec != failed || failed == Codec::H264 {
        return false;
    }
    if failed != Codec::Riv || settings.riv_video_mask == 0 {
        settings.codec = Codec::H264;
    }
    settings.riv_video_mask = 0;
    true
}

pub fn oriented(mut size: ExtensionResolution, landscape: bool) -> ExtensionResolution {
    if (size.width > size.height) != landscape {
        std::mem::swap(&mut size.width, &mut size.height);
    }
    size
}

/// 只用已开启的扩展屏的确认值更新下次握手。未确认的字段保持原值。
pub fn confirmed_extension(
    size: ExtensionResolution,
    position: ExtensionPosition,
    landscape: Option<bool>,
    confirmed: Option<ExtensionPosition>,
) -> (ExtensionResolution, ExtensionPosition) {
    (
        landscape.map_or(size, |wide| oriented(size, wide)),
        confirmed.unwrap_or(position),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_retries_only_network_loss_with_a_pin_and_never_waits_for_a_relay() {
        let mut opts = ConnectOptions {
            automatic: true,
            failures: 99,
            ..Default::default()
        };
        assert_eq!(
            on_lan_failure(&opts)(Problem::HostEnded).recovery,
            Retry::Stop
        );
        opts.host_key = Some("11".repeat(32));
        for p in [Problem::HostEnded, Problem::HostUnresponsive] {
            assert_eq!(
                on_lan_failure(&opts)(p).recovery,
                Retry::After {
                    delay_ms: 8000,
                    failures: 100
                }
            );
        }
        for p in [
            Problem::Kicked,
            Problem::HostKeyChanged,
            Problem::HostOffline,
            Problem::PairingRequired,
        ] {
            assert_eq!(on_lan_failure(&opts)(p).recovery, Retry::Stop);
        }
        opts.pairing = Some("000000".into());
        assert_eq!(
            on_lan_failure(&opts)(Problem::HostUnresponsive).recovery,
            Retry::Stop
        );
    }

    fn retry(problem: &Problem, options: &ConnectOptions, automatic: bool, failures: u32) -> Retry {
        let opts = ConnectOptions {
            automatic,
            failures,
            ..options.clone()
        };
        on_failure(&opts)(problem.clone()).recovery
    }

    fn saved() -> ConnectOptions {
        ConnectOptions {
            resume: Some([1; 16]),
            host_key: Some("12".repeat(32)),
            ..Default::default()
        }
    }

    #[test]
    fn only_an_established_session_retries_transient_failures_with_capped_backoff() {
        for problem in [
            Problem::ServerLost {
                detail: "lost".into(),
            },
            Problem::ServerUnreachable {
                detail: "offline".into(),
            },
            Problem::NotConnected,
            Problem::ServerTimeout,
            Problem::HostUnresponsive,
            Problem::HostEnded,
        ] {
            assert_eq!(retry(&problem, &saved(), false, 2), Retry::Stop);
            for (attempt, seconds) in [(0, 1), (1, 2), (2, 4), (3, 8), (u32::MAX, 8)] {
                assert_eq!(
                    retry(&problem, &saved(), true, attempt),
                    Retry::After {
                        delay_ms: seconds * 1_000,
                        failures: attempt.saturating_add(1),
                    }
                );
            }
        }
        for problem in [
            Problem::CertMismatch,
            Problem::Incompatible {
                server: 1,
                client: 2,
            },
            Problem::HostKeyChanged,
            Problem::PairingRequired,
            Problem::PairingFailed,
            Problem::CodeChanged,
            Problem::RateLimited,
            Problem::HostBusy,
            Problem::CodeNotFound,
            Problem::Kicked,
        ] {
            assert_eq!(retry(&problem, &saved(), true, 0), Retry::Stop);
            assert_eq!(after_close(&problem), Retry::Stop);
        }
        // Unknown handshake errors are not replayed. Once established,
        // stream I/O errors can also arrive wrapped in anyhow::Error.
        assert_eq!(
            retry(&Problem::failed("unknown"), &saved(), true, 0),
            Retry::Stop
        );
        assert_eq!(
            after_close(&Problem::failed("stream reset")),
            Retry::After {
                delay_ms: 1000,
                failures: 0
            }
        );
    }

    #[test]
    fn bridge_decisions_are_explicit_and_never_include_the_credentials() {
        let options = ConnectOptions {
            automatic: true,
            failures: 2,
            ..saved()
        };
        let json = |reason| serde_json::to_value(on_failure(&options)(reason)).unwrap();
        assert_eq!(
            json(Problem::HostUnresponsive),
            serde_json::json!({
                "kind":"hostUnresponsive", "recovery":{"action":"after","delayMs":4000,"failures":3}
            })
        );
        assert_eq!(
            json(Problem::HostOffline)["recovery"]["action"],
            "whenOnline"
        );
        assert_eq!(json(Problem::Kicked)["recovery"]["action"], "stop");
        let initial = ConnectOptions::default();
        assert_eq!(
            retry(&Problem::NotConnected, &initial, false, 1),
            Retry::After {
                delay_ms: 2000,
                failures: 2
            }
        );
        assert_eq!(
            retry(&Problem::ServerTimeout, &initial, false, 0),
            Retry::Stop
        );
    }

    #[test]
    fn offline_is_event_driven_and_pairing_is_never_replayed() {
        let mut options = saved();
        assert!(retry_revoked(&options));
        assert_eq!(resume_for_attempt(&options), options.resume);
        assert!(!retry_revoked(&ConnectOptions {
            automatic: true,
            ..options.clone()
        }));
        assert_eq!(retry(&Problem::Kicked, &options, false, 0), Retry::Stop);
        for automatic in [false, true] {
            assert_eq!(
                retry(&Problem::HostOffline, &options, automatic, 3),
                Retry::WhenOnline
            );
        }
        options.pairing = Some("  ".into());
        assert_eq!(resume_for_attempt(&options), options.resume);
        assert_eq!(
            retry(&Problem::HostOffline, &options, false, 0),
            Retry::WhenOnline
        );
        options.pairing = Some("654321".into());
        assert_eq!(resume_for_attempt(&options), None);
        assert!(!retry_revoked(&options));
        for problem in [
            Problem::HostOffline,
            Problem::Kicked,
            Problem::ServerTimeout,
        ] {
            for automatic in [false, true] {
                assert_eq!(retry(&problem, &options, automatic, 0), Retry::Stop);
            }
        }
        options = saved();
        options.host_key = None;
        assert_eq!(
            retry(&Problem::ServerTimeout, &options, true, 0),
            Retry::Stop
        );
        options = saved();
        options.resume = None;
        assert_eq!(retry(&Problem::Kicked, &options, false, 0), Retry::Stop);
        assert_eq!(
            retry(&Problem::ServerTimeout, &options, true, 0),
            Retry::Stop
        );
    }

    #[test]
    fn both_peers_must_support_the_requested_codec() {
        for codec in [
            Codec::H265,
            Codec::AV1,
            Codec::AV1High,
            Codec::Riv,
            Codec::Unknown(91),
        ] {
            let request = QualitySettings {
                codec,
                riv_video_mask: 0xff,
                video_paused: true,
                fps: 45,
                ..Default::default()
            };
            let baseline = QualitySettings {
                codec: Codec::H264,
                riv_video_mask: 0,
                ..request
            };
            for (host, local) in [
                (vec![Codec::H264], true),
                (vec![codec], false),
                (vec![], true),
            ] {
                let mut q = request;
                assert!(negotiate(&mut q, Some(&host), |_| local, || unreachable!()));
                assert_eq!(q, baseline);
                assert!(!negotiate(
                    &mut q,
                    Some(&host),
                    |_| local,
                    || unreachable!()
                ));
            }
            let mut q = request;
            negotiate(&mut q, Some(&[codec]), |_| true, || 0x14);
            assert_eq!(q.codec, codec.or_h264());
            assert_eq!(q.riv_video_mask, if codec == Codec::Riv { 0x14 } else { 0 });
        }
    }

    #[test]
    fn riv_recomputes_the_mask_once_and_advances_only_on_a_new_stage() {
        let mut q = QualitySettings {
            codec: Codec::Riv,
            ..Default::default()
        };
        assert!(negotiate(&mut q, None, |_| true, || 0x14));
        assert_eq!(q.riv_video_mask, 0x14);
        let host = Some([Codec::H264, Codec::Riv].as_slice());
        assert!(!negotiate(&mut q, host, |_| true, || 0x1c));
        assert!(!fallback(&mut q, Codec::AV1));
        assert!(matches_stage(&q, Some(true)));
        assert!(fallback(&mut q, Codec::Riv));
        assert_eq!((q.codec, q.riv_video_mask), (Codec::Riv, 0));
        assert!(!negotiate(&mut q, host, |_| true, || unreachable!()));
        assert!(!matches_stage(&q, Some(true)));
        assert!(!matches_stage(&q, None));
        assert!(matches_stage(&q, Some(false)));
        assert!(fallback(&mut q, Codec::Riv));
        assert_eq!((q.codec, q.riv_video_mask), (Codec::H264, 0));
        assert!(!fallback(&mut q, Codec::Riv));
        assert!(!fallback(&mut q, Codec::H264));
    }

    #[test]
    fn partial_extension_confirmations_are_idempotent() {
        use ExtensionPosition::*;
        let wide = ExtensionResolution {
            width: 2560,
            height: 1080,
        };
        let tall = oriented(wide, false);
        assert_eq!((tall.width, tall.height), (1080, 2560));
        assert_eq!(
            confirmed_extension(wide, Right, Some(false), Some(Above)),
            (tall, Above)
        );
        assert_eq!(
            confirmed_extension(tall, Above, Some(false), None),
            (tall, Above)
        );
        assert_eq!(
            confirmed_extension(tall, Above, None, Some(Left)),
            (tall, Left)
        );
        assert_eq!(
            confirmed_extension(tall, Left, Some(true), None),
            (wide, Left)
        );
    }
}
