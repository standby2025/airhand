//! Shared choices and codec policy for saved devices, manual launches and
//! live sessions. Only the latter negotiate decoder capabilities at runtime.
use crate::ui::tr;
use airhand_link::controller::policy;
pub use airhand_link::controller::policy::fallback;
use airhand_player::DecodeFailure;
use airhand_profile::ViewStyle;
use airhand_proto::session::{Codec, QualitySettings};

pub const FRAME_RATES: [u8; 6] = [15, 24, 30, 60, 90, 120];

pub fn display_modes() -> [(ViewStyle, &'static str); 2] {
    [
        (ViewStyle::LocalFit, tr("适应窗口", "Fit")),
        (ViewStyle::Native, tr("原始大小", "Actual size")),
    ]
}

pub fn mbps(kbps: u32) -> f32 {
    kbps as f32 / 1000.
}

/// Read decimal Mbps as whole kbps without rounding the user's input.
pub fn parse_mbps(text: &str) -> Option<u32> {
    let text = text.trim();
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if fraction.len() > 3
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let kbps = format!("{whole}{fraction:0<3}").parse().ok()?;
    (500..=100_000).contains(&kbps).then_some(kbps)
}

/// The cap is a preference, never the size of a particular window. Native
/// (fixed, zero) and Auto with no preset limit are different choices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resolution {
    pub cap: u16,
    pub auto: bool,
}

impl Resolution {
    pub fn choices(
        self,
        q: QualitySettings,
        allow_auto: bool,
    ) -> impl Iterator<Item = (Self, &'static str)> {
        let auto = allow_auto.then(|| {
            // Switching a preset to a fixed size and back restores its cap.
            // For custom rates keep the user's limit instead of raising it.
            let cap = if self.auto {
                self.cap
            } else {
                Preset::ALL
                    .into_iter()
                    .map(Preset::values)
                    .find(|&(fps, kbps, _)| (fps, kbps) == (q.fps, q.bitrate_kbps))
                    .map_or(self.cap, |(_, _, cap)| cap)
            };
            (Self { auto: true, cap }, tr("自动", "Auto"))
        });
        auto.into_iter().chain(
            [
                (720, "720p"),
                (1080, "1080p"),
                (1440, "1440p"),
                (2160, "4K"),
                (0, tr("原始", "Native")),
            ]
            .map(|(cap, title)| (Self { auto: false, cap }, title)),
        )
    }
}

/// Keep the video presets in sync with `web/ui/src/lib/presets.ts`. Changing
/// presets never changes the preferred decoder or a physical display size.
#[derive(Clone, Copy)]
pub enum Preset {
    Saver,
    Balanced,
    Smooth,
    Hd,
    Original,
}

impl Preset {
    pub const ALL: [Self; 5] = [
        Self::Saver,
        Self::Balanced,
        Self::Smooth,
        Self::Hd,
        Self::Original,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Saver => tr("省流", "Data saver"),
            Self::Balanced => tr("均衡", "Balanced"),
            Self::Smooth => tr("流畅", "Smooth"),
            Self::Hd => tr("高清", "HD"),
            Self::Original => tr("原画", "Original"),
        }
    }

    fn values(self) -> (u8, u32, u16) {
        match self {
            Self::Saver => (24, 1_200, 720),
            Self::Balanced => (30, 4_000, 1080),
            Self::Smooth => (60, 8_000, 1080),
            Self::Hd => (60, 16_000, 1440),
            Self::Original => (60, 30_000, 0),
        }
    }

    pub fn matches(self, settings: QualitySettings, auto: bool) -> bool {
        auto == self.auto_resolution()
            && self.values() == (settings.fps, settings.bitrate_kbps, settings.max_short)
    }

    fn auto_resolution(self) -> bool {
        !matches!(self, Self::Original)
    }
}

#[derive(Clone, Copy)]
pub enum QualityEdit {
    Preset(Preset),
    Codec(Codec),
    Resolution(Resolution),
    Fps(u8),
    Bitrate(u32),
    Adaptive(bool),
}

impl QualityEdit {
    pub fn select(self, settings: &mut QualitySettings, auto_resolution: &mut bool) {
        match self {
            Self::Preset(preset) => *auto_resolution = preset.auto_resolution(),
            Self::Resolution(resolution) => *auto_resolution = resolution.auto,
            _ => {}
        }
        self.apply(settings);
    }

    pub fn apply(self, settings: &mut QualitySettings) {
        match self {
            Self::Preset(preset) => {
                (settings.fps, settings.bitrate_kbps, settings.max_short) = preset.values();
                settings.adaptive = true;
            }
            Self::Codec(codec) => {
                settings.codec = codec;
                settings.riv_video_mask = 0;
            }
            Self::Resolution(resolution) => settings.max_short = resolution.cap,
            Self::Fps(fps) => settings.fps = fps,
            Self::Bitrate(kbps) => settings.bitrate_kbps = kbps,
            Self::Adaptive(enabled) => settings.adaptive = enabled,
        }
    }
}

pub const CODECS: [Codec; 5] = [
    Codec::Riv,
    Codec::AV1,
    Codec::H265,
    Codec::H264,
    Codec::AV1High,
];

pub fn codec_name(codec: Codec) -> &'static str {
    match codec {
        Codec::H264 => "H.264",
        Codec::H265 => "HEVC",
        Codec::AV1 => "AV1",
        Codec::AV1High => tr("AV1 真彩", "AV1 4:4:4"),
        Codec::Riv => "RIV",
        _ => tr("未知", "Unknown"),
    }
}

pub fn negotiated(codec: Codec) -> (Codec, u8) {
    let mut settings = QualitySettings {
        codec,
        ..Default::default()
    };
    negotiate(&mut settings, None);
    (settings.codec, settings.riv_video_mask)
}

fn negotiate(settings: &mut QualitySettings, encoders: Option<&[Codec]>) -> bool {
    policy::negotiate(
        settings,
        encoders,
        airhand_player::supported,
        airhand_player::riv_video_mask,
    )
}

/// Apply the authenticated Hello to the live request, not the saved preference.
pub fn fit_host(settings: &mut QualitySettings, codecs: &[Codec]) -> bool {
    negotiate(settings, Some(codecs))
}

pub fn fallback_for(settings: &mut QualitySettings, failure: DecodeFailure) -> bool {
    policy::matches_stage(settings, failure.riv_hybrid) && fallback(settings, failure.codec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_mbps_preserves_each_kbps_and_omits_trailing_zeros() {
        assert_eq!(mbps(100_000).to_string(), "100");
        assert_eq!(mbps(1_200).to_string(), "1.2");
        assert_eq!(parse_mbps(" .5 "), Some(500));
        assert_eq!(parse_mbps("12.050"), Some(12_050));
        for kbps in 500..=100_000 {
            assert_eq!(parse_mbps(&mbps(kbps).to_string()), Some(kbps));
        }
    }

    #[test]
    fn custom_mbps_rejects_out_of_range_or_imprecise_input() {
        for text in [
            "", ".", "-1", "0.499", "100.001", "100000", "4.0001", "1.2.3", "1e1", "8 Mbps",
        ] {
            assert_eq!(parse_mbps(text), None, "{text}");
        }
    }

    #[test]
    fn host_without_riv_gets_one_h264_update_and_keeps_the_live_quality() {
        let mut q = QualitySettings {
            codec: Codec::Riv,
            riv_video_mask: 0x14,
            draw_cursor: true,
            fps: 90,
            ..Default::default()
        };
        let hello = [Codec::H264, Codec::H265];
        assert!(fit_host(&mut q, &hello));
        assert_eq!((q.codec, q.riv_video_mask), (Codec::H264, 0));
        assert!(q.draw_cursor && q.fps == 90);
        assert!(!fit_host(&mut q, &hello));
    }

    #[test]
    fn simultaneous_stream_failures_cannot_skip_lossless_riv() {
        let mut q = QualitySettings {
            codec: Codec::Riv,
            riv_video_mask: 0x14,
            ..Default::default()
        };
        let riv = |riv_hybrid| DecodeFailure {
            codec: Codec::Riv,
            riv_hybrid,
        };
        assert!(fallback_for(&mut q, riv(Some(true))));
        assert!(!fallback_for(&mut q, riv(Some(true))));
        assert!(!fallback_for(&mut q, riv(None)));
        assert!(!fit_host(&mut q, &[Codec::Riv]));
        assert_eq!((q.codec, q.riv_video_mask), (Codec::Riv, 0));
        assert!(fallback_for(&mut q, riv(Some(false))));
        assert_eq!(q.codec, Codec::H264);
        assert!(!fallback_for(&mut q, riv(Some(false))));
    }

    #[test]
    fn quality_presets_keep_codec_and_restore_adaptive_rate() {
        assert!(Preset::Balanced.matches(QualitySettings::default(), true));
        for preset in Preset::ALL {
            let mut q = QualitySettings {
                codec: Codec::H265,
                adaptive: false,
                ..QualitySettings::default()
            };
            let mut auto = false;
            QualityEdit::Preset(preset).select(&mut q, &mut auto);
            assert!(preset.matches(q, auto));
            assert_eq!(auto, q.max_short != 0);
            assert!(q.adaptive);
            assert_eq!(q.codec, Codec::H265);
            assert_eq!(q, q.sanitized());
            assert!(FRAME_RATES.contains(&q.fps));
            let selection = Resolution {
                auto,
                cap: q.max_short,
            };
            assert_eq!(
                selection
                    .choices(q, true)
                    .filter(|(r, _)| *r == selection)
                    .count(),
                1
            );
            assert_eq!(selection.choices(q, false).count(), 5);
        }
    }

    #[test]
    fn fixed_and_native_stop_following_the_window_and_auto_restores_the_preset() {
        let mut q = QualitySettings::default();
        let mut auto = true;
        for cap in [1080, 720, 2160, 0] {
            let fixed = Resolution { auto: false, cap };
            QualityEdit::Resolution(fixed).select(&mut q, &mut auto);
            assert!(!auto);
            assert_eq!(q.max_short, cap);
            assert!(!Preset::Balanced.matches(q, auto));
            let (first, _) = fixed.choices(q, true).next().unwrap();
            QualityEdit::Resolution(first).select(&mut q, &mut auto);
            assert!(auto && Preset::Balanced.matches(q, auto));
        }
    }
}
