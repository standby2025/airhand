//! Recovery belongs to one stream, not to the decoder instance that just
//! failed. In particular an IDR proves nothing about reference decoding.

use super::{Codec, DecodeFailure, VideoHeader};

const FAILED_GOPS: u8 = 2;

#[derive(Default)]
pub(super) struct Recovery {
    format: Option<(DecodeFailure, u16, u16)>,
    failed_gops: u8,
    waiting_video: bool,
    software: bool,
    reported: bool,
}

impl Recovery {
    fn format(h: VideoHeader, data: &[u8]) -> (DecodeFailure, u16, u16) {
        (DecodeFailure::keyframe(h.codec, data), h.width, h.height)
    }

    pub fn matches(&self, key: VideoHeader, data: &[u8]) -> bool {
        self.format == Some(Self::format(key, data))
    }

    /// Only a transport key can select a new format or RIV negotiation stage.
    pub fn begin(&mut self, h: VideoHeader, data: &[u8]) -> bool {
        if h.key {
            let format = Some(Self::format(h, data));
            if self.format != format {
                *self = Self {
                    format,
                    ..Default::default()
                };
            }
        }
        self.software
    }

    fn current(&self, h: VideoHeader) -> Option<DecodeFailure> {
        let (failure, width, height) = self.format?;
        ((failure.codec, width, height) == (h.codec, h.width, h.height)).then_some(failure)
    }

    pub fn decoded(&mut self, h: VideoHeader, video_key: Option<bool>) {
        // RIV can send a lossless refresh, desktop edits and an independent
        // video update before retrying the broken video prediction chain.
        if !h.key && (!self.waiting_video || video_key == Some(false)) {
            self.failed_gops = 0;
            self.waiting_video = false;
            self.reported = false;
        }
    }

    pub fn failed(&mut self, h: VideoHeader, native: bool, video_key: Option<bool>) {
        if h.key || self.current(h).is_none() {
            return;
        }
        // The inbox discards all dependent packets after the first failure,
        // so no GOP can contribute more than one strike.
        self.waiting_video |= video_key.is_some();
        self.failed_gops = self.failed_gops.saturating_add(1);
        if self.failed_gops >= FAILED_GOPS && native && matches!(h.codec, Codec::H264 | Codec::AV1)
        {
            // Never replay a delta on an empty software decoder. Stay on
            // software for this format even after a good predicted picture.
            self.software = true;
            self.failed_gops = 0;
            tracing::warn!(stream = h.stream, codec = ?h.codec, "switching to software at next keyframe");
        }
    }

    /// An undecodable key is conclusive immediately. Deltas first get a
    /// fresh GOP; built-in AV1 gets its own chance before renegotiation.
    pub fn report(&mut self, h: VideoHeader) -> Option<DecodeFailure> {
        let failure = self.current(h)?;
        if self.reported || h.codec == Codec::H264 || (!h.key && self.failed_gops < FAILED_GOPS) {
            return None;
        }
        self.reported = true;
        Some(failure)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Pipeline, Video};
    use anyhow::{Context, Result};
    use riv_hybrid::{Budget, NoVideo, Sender, Session, Size, Video as Layer};
    use std::sync::mpsc;
    use std::time::Duration;

    fn key(codec: Codec) -> VideoHeader {
        VideoHeader {
            codec,
            key: true,
            width: 64,
            height: 64,
            ..Default::default()
        }
    }

    fn delta(key: VideoHeader) -> VideoHeader {
        VideoHeader { key: false, ..key }
    }

    #[test]
    fn native_delta_failures_survive_good_keys_and_restart_in_software() -> Result<()> {
        // Script native outcomes without touching a platform device, then
        // decode the first independent picture with the real built-in codec.
        let h264 = openh264::encoder::Encoder::new()?
            .encode(&openh264::formats::YUVBuffer::new(64, 64))?
            .to_vec();
        for (codec, data) in [
            (Codec::H264, &h264[..]),
            (Codec::AV1, crate::tests::RED_AV1),
        ] {
            let mut pipeline = Pipeline::new(true);
            let key = key(codec);
            let delta = delta(key);
            for _ in 0..2 {
                assert!(!pipeline.recovery.begin(key, data));
                pipeline.recovery.decoded(key, None);
                pipeline.recovery.failed(delta, true, None);
                pipeline.restart(true);
                assert_eq!(pipeline.recovery.report(delta), None);
            }
            assert!(pipeline.recovery.begin(key, data));
            let frame = pipeline.decode(key, data)?.context("no software picture")?;
            assert!(!frame.is_gpu() && pipeline.video.native.is_none());
            assert_eq!(frame.into_rgba()?.len(), 64 * 64 * 4);
            pipeline.recovery.decoded(delta, None);
            pipeline.restart(false);
            assert!(pipeline.recovery.begin(key, data));

            // H.264 is the terminal codec. AV1 software failures can still
            // request H.264; the first lost software GOP alone cannot.
            for attempt in 1..=3 {
                pipeline.recovery.decoded(key, None);
                pipeline.recovery.failed(delta, false, None);
                let report = pipeline.recovery.report(delta);
                assert_eq!(report.is_some(), attempt == 2 && codec == Codec::AV1);
            }
            let resized = VideoHeader { width: 128, ..key };
            assert!(!pipeline.recovery.begin(resized, data));
        }
        Ok(())
    }

    #[test]
    fn predicted_progress_resets_strikes_and_unrelated_deltas_do_not_change_format() {
        for codec in [Codec::H265, Codec::AV1High] {
            let mut recovery = Recovery::default();
            let key = key(codec);
            let delta = delta(key);
            let unrelated = VideoHeader { width: 32, ..delta };
            recovery.begin(key, &[]);
            recovery.failed(delta, true, None);
            assert_eq!(recovery.report(delta), None);
            recovery.decoded(key, None);
            recovery.decoded(delta, None);
            for attempt in 1..=3 {
                recovery.begin(key, &[]);
                recovery.decoded(key, None);
                recovery.failed(unrelated, true, None);
                assert_eq!(recovery.report(unrelated), None);
                recovery.failed(delta, true, None);
                assert_eq!(
                    recovery.report(delta),
                    (attempt == 2).then_some(DecodeFailure {
                        codec,
                        riv_hybrid: None
                    })
                );
            }
            recovery.decoded(delta, None);
            recovery.failed(key, false, None);
            assert_eq!(recovery.report(key).unwrap().codec, codec);
        }
    }

    #[test]
    fn riv_desktop_and_video_idr_cannot_mask_repeated_video_delta_failures() -> Result<()> {
        let mut recovery = Recovery::default();
        let key = key(Codec::Riv);
        let delta = delta(key);
        let size = Size::new(64, 64)?;
        for id in 1..=2 {
            let header = Session::new(id, size, 30, Some(Layer::Hevc))?.header();
            recovery.begin(key, &header);
            recovery.decoded(key, None);
            recovery.decoded(delta, None);
            recovery.decoded(delta, Some(true));
            recovery.failed(delta, false, Some(false));
            assert_eq!(
                recovery.report(delta).map(|f| f.riv_hybrid),
                (id == 2).then_some(Some(true))
            );
        }
        let lossless = Session::new(3, size, 30, None)?.header();
        assert!(!recovery.matches(key, &lossless));
        recovery.begin(key, &lossless);
        recovery.failed(delta, false, None);
        assert_eq!(recovery.report(delta), None);
        Ok(())
    }

    #[test]
    fn worker_reports_failed_riv_deltas_using_each_actual_session_header() -> Result<()> {
        let (present, frames) = mpsc::channel();
        let (recover, requests) = mpsc::channel();
        let (report, failures) = mpsc::channel();
        let video = Video::start(
            0,
            false,
            move |_| {
                let _ = present.send(());
            },
            move || {
                let _ = recover.send(());
            },
            move |failure| {
                let _ = report.send(failure);
            },
        )?;
        let wait = Duration::from_secs(3);
        let key = key(Codec::Riv);
        let submit = |header: VideoHeader, data: &[u8]| {
            let mut packet = header.encode().to_vec();
            packet.extend_from_slice(data);
            video.submit(header, packet);
        };
        for layer in [Some(Layer::H264), None] {
            let session = Session::new(1, Size::new(64, 64)?, 30, layer)?;
            let budget = Budget {
                refresh: 500_000,
                delta: 500_000,
            };
            let refresh = Sender::new(session)
                .submit_framed(
                    &vec![0; session.size().bytes()],
                    budget,
                    false,
                    &mut NoVideo,
                )?
                .context("missing refresh")?;
            for attempt in 1..=2 {
                submit(key, &refresh.data);
                frames.recv_timeout(wait)?;
                submit(delta(key), &[0]); // No session header on the broken record.
                requests.recv_timeout(wait)?;
                assert_eq!(
                    failures.try_recv().ok(),
                    (attempt == 2).then_some(DecodeFailure {
                        codec: Codec::Riv,
                        riv_hybrid: Some(layer.is_some()),
                    })
                );
            }
        }
        let stats = video.sample();
        assert_eq!((stats.decoded, stats.errors, stats.recovery), (4, 4, 4));
        Ok(())
    }
}
