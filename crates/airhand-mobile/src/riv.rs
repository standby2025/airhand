//! One ordered receiver per mobile playback queue. The platform retains two
//! textures, not a flattened picture. Video bytes are a range of the input
//! packet; only changed desktop pixels cross the graphics API.
use airhand_proto::{media::MAX_VIDEO_PACKET, session::Codec};
use anyhow::{Context, Result, ensure};
use riv_hybrid::{HEADER, Region, ScreenId, Session, Size, SurfaceReceiver, Video, VideoSet};

pub(crate) fn codec(v: Video) -> Codec {
    match v {
        Video::H264 => Codec::H264,
        Video::Hevc => Codec::H265,
        Video::Av1 => Codec::AV1,
    }
}

pub(crate) fn video(c: Codec) -> Option<Video> {
    match c {
        Codec::H264 => Some(Video::H264),
        Codec::H265 => Some(Video::Hevc),
        Codec::AV1 => Some(Video::Av1),
        _ => None,
    }
}

/// Native ABI, not a wire format. Desktop and video xywh, Airhand video ID
/// (-1 if absent), reset, byte offset and length relative to the RIV payload.
/// A video rectangle with zero length reuses the last hardware picture.
pub type Update = [i32; 12];

#[derive(Default)]
pub struct Decoder {
    stream: Option<Stream>,
    rgba: Vec<u8>,
}

struct Stream {
    session: Session,
    receiver: SurfaceReceiver<()>,
    cached: Option<ScreenId>,
}

impl Decoder {
    /// Consume on the decode thread only. Invalidate the whole stream after
    /// any failed platform decode, missing output, or lost graphics context.
    pub fn decode(
        &mut self,
        key: bool,
        w: usize,
        h: usize,
        mask: u8,
        packet: &[u8],
    ) -> Result<Update> {
        ensure!(packet.len() <= MAX_VIDEO_PACKET, "oversized RIV message");
        let size = Size::new(w, h)?;
        let (mut next, record) = if key {
            let (header, record) = packet
                .split_at_checked(HEADER)
                .context("short RIV header")?;
            let session = Session::parse(header)?;
            ensure!(session.size() == size, "RIV canvas mismatch");
            (
                Some(Stream {
                    session,
                    receiver: SurfaceReceiver::new(session),
                    cached: None,
                }),
                record,
            )
        } else {
            (None, packet)
        };
        let stream = next
            .as_mut()
            .or(self.stream.as_mut())
            .context("missing RIV refresh")?;
        ensure!(stream.session.size() == size, "RIV resize without refresh");
        if let Some(v) = stream.session.video() {
            ensure!(
                VideoSet::from_bits(mask).contains(v),
                "unnegotiated RIV video"
            );
        }
        let mut update = [0; 12];
        update[8] = -1;
        let rx = &mut stream.receiver;
        rx.apply_sized(record, |unit, reset, coded| {
            // apply_sized borrows the access unit from the original record.
            let offset = (unit.as_ptr() as usize).wrapping_sub(packet.as_ptr() as usize);
            if offset > packet.len() || unit.len() > packet.len() - offset {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            update[9..].copy_from_slice(&[reset.into(), offset as i32, unit.len() as i32]);
            Ok((coded, ()))
        })?;
        if rx.video().is_some() {
            let rect = rx.video_region().unwrap_or_else(|| Region::full(size));
            update[4..8].copy_from_slice(&xywh(rect));
            update[8] = codec(stream.session.video().context("missing video codec")?).code() as i32;
        }
        let mut used = 0;
        if let Some(screen) = rx.screen_update(stream.cached) {
            if let Some(r) = screen.regions.iter().copied().reduce(|a, b| Region {
                left: a.left.min(b.left),
                top: a.top.min(b.top),
                right: a.right.max(b.right),
                bottom: a.bottom.max(b.bottom),
            }) {
                update[..4].copy_from_slice(&xywh(r));
                let stride = r.right - r.left;
                used = r.pixels() * 4;
                self.rgba.resize(used, 255);
                if stride == w {
                    yuvutils_rs::rgb_to_rgba(
                        &screen.rgb[r.top * w * 3..r.bottom * w * 3],
                        w as u32 * 3,
                        &mut self.rgba,
                        w as u32 * 4,
                        w as u32,
                        (r.bottom - r.top) as u32,
                    )?;
                } else {
                    for (y, row) in (r.top..r.bottom).zip(self.rgba.chunks_exact_mut(stride * 4)) {
                        let start = (y * w + r.left) * 3;
                        let rgb = &screen.rgb[start..start + stride * 3];
                        for (src, dst) in rgb
                            .as_chunks::<3>()
                            .0
                            .iter()
                            .zip(row.as_chunks_mut::<4>().0)
                        {
                            dst[..3].copy_from_slice(src);
                        }
                    }
                }
            }
            // A full-screen video does not invalidate the separate desktop texture.
            stream.cached = Some(screen.id);
        }
        self.rgba.truncate(used);
        if next.is_some() {
            self.stream = next;
        }
        Ok(update)
    }

    /// Tightly packed RGBA for update[0..4]. Borrow only until the next decode.
    pub fn pixels(&self) -> &[u8] {
        &self.rgba
    }
}

fn xywh(r: Region) -> [i32; 4] {
    [
        r.left as i32,
        r.top as i32,
        (r.right - r.left) as i32,
        (r.bottom - r.top) as i32,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use riv_hybrid::{AccessUnit, Budget, NoVideo, Partition, Sender, VideoEncoder};

    const ROOM: Budget = Budget {
        refresh: 1_000_000,
        delta: 500_000,
    };
    const ONLY_VIDEO: Budget = Budget {
        refresh: 0,
        delta: 0,
    };

    /// `cargo test --release -p airhand-mobile riv_sparse_1080p -- --ignored --nocapture`
    /// Measures only native receive + RGBA preparation, not transport, JNI or GPU time.
    #[test]
    #[ignore = "release-mode microbenchmark"]
    fn riv_sparse_1080p() -> Result<()> {
        let size = Size::new(1920, 1080)?;
        let mut tx = Sender::new(Session::new(1, size, 60, None)?);
        let mut rx = Decoder::default();
        let mut rgb = vec![0; size.bytes()];
        let mut times = Vec::with_capacity(300);
        let mut bytes = 0;
        for tick in 0..=300 {
            let start = 3 * (1920 * (tick * 7 % 1060) + 340);
            for row in 0..16 {
                let pos = start + row * 1920 * 3;
                rgb[pos..pos + 48 * 3].fill((tick % 254 + 1) as u8);
            }
            let packet = tx.submit_framed(&rgb, ROOM, false, &mut NoVideo)?.unwrap();
            let at = std::time::Instant::now();
            let fields = rx.decode(packet.key, 1920, 1080, 0, &packet.data)?;
            let elapsed = at.elapsed();
            assert_eq!(rx.pixels().len(), (fields[2] * fields[3] * 4) as usize);
            if tick != 0 {
                times.push(elapsed);
                bytes += rx.pixels().len();
            }
        }
        times.sort_unstable();
        println!(
            "RIV 1080p sparse: median {:?}, p95 {:?}, mean upload {} B",
            times[150],
            times[284],
            bytes / 300
        );
        assert!(
            bytes / 300 < 1920 * 1080 * 4 / 100,
            "unexpected full-canvas updates"
        );
        Ok(())
    }

    struct Picture(Vec<u8>);
    impl VideoEncoder for Picture {
        fn supports_regions(&self) -> bool {
            true
        }
        fn encode_region(
            &mut self,
            rgb: &[u8],
            _: Region,
            key: bool,
        ) -> std::io::Result<AccessUnit> {
            self.encode(rgb, key)
        }
        fn encode(&mut self, _: &[u8], key: bool) -> std::io::Result<AccessUnit> {
            Ok(AccessUnit {
                bytes: self.0.clone(),
                key,
            })
        }
    }

    #[test]
    fn mobile_layers_are_borrowed_and_survive_an_edit_and_reveal() -> Result<()> {
        for v in VideoSet::ALL.iter() {
            let mask = VideoSet::only(v).bits();
            let size = Size::new(320, 256)?;
            let mut tx = Sender::new(Session::new(17, size, 30, Some(v))?);
            let mut rx = Decoder::default();
            let mut rgb = vec![0; size.bytes()];
            let key = tx.submit_framed(&rgb, ROOM, false, &mut NoVideo)?.unwrap();
            assert!(rx.decode(true, 320, 256, 0, &key.data).is_err());
            assert!(rx.decode(true, 256, 320, mask, &key.data).is_err());
            let u = rx.decode(true, 320, 256, mask, &key.data)?;
            assert_eq!(u[..4], [0, 0, 320, 256]);
            assert_eq!(rx.pixels(), [0, 0, 0, 255].repeat(320 * 256));
            tx.set_partition(Partition::Fixed(Region {
                left: 192,
                top: 128,
                right: 320,
                bottom: 256,
            }))?;
            let mut picture = Picture(vec![7, 8, 9, 10]);
            rgb[3 * (320 * 128 + 192)] = 255;
            let window = tx.submit_framed(&rgb, ROOM, false, &mut picture)?.unwrap();
            let u = rx.decode(false, 320, 256, mask, &window.data)?;
            assert_eq!(u[4..10], [192, 128, 128, 128, codec(v).code() as i32, 1]);
            assert_eq!(&window.data[u[10] as usize..][..u[11] as usize], picture.0);
            assert!(rx.pixels().is_empty());
            rgb[..3].copy_from_slice(&[54, 31, 11]);
            let edit = tx.submit_framed(&rgb, ROOM, false, &mut picture)?.unwrap();
            let u = rx.decode(false, 320, 256, mask, &edit.data)?;
            assert_eq!(u[11], 0);
            assert_eq!(u[6], 128);
            assert_eq!(&rx.pixels()[..4], &[54, 31, 11, 255]);
            assert!(rx.pixels().len() < 320 * 256 * 4);
            tx.set_partition(Partition::Whole)?;
            rgb[3 * (320 * 128 + 192)] = 0;
            let reveal = tx.submit_framed(&rgb, ROOM, false, &mut picture)?.unwrap();
            let u = rx.decode(false, 320, 256, mask, &reveal.data)?;
            assert_eq!(u[8], -1);
            rgb.fill(63);
            let full = tx
                .submit_framed(&rgb, ONLY_VIDEO, false, &mut picture)?
                .unwrap();
            let u = rx.decode(false, 320, 256, mask, &full.data)?;
            assert_eq!(u[4..8], [0, 0, 320, 256]);
            assert_eq!(u[9], 1);
            assert!(!full.key);
            assert!(rx.pixels().is_empty());
        }
        Ok(())
    }

    #[test]
    fn loss_and_corruption_require_refresh_then_allow_portrait_resize() -> Result<()> {
        let size = Size::new(320, 256)?;
        let mut tx = Sender::new(Session::new(1, size, 30, None)?);
        let mut rx = Decoder::default();
        let mut rgb = vec![0; size.bytes()];
        let key = tx.submit_framed(&rgb, ROOM, false, &mut NoVideo)?.unwrap();
        rx.decode(true, 320, 256, 0, &key.data)?;
        for n in [0, HEADER - 1, HEADER, key.data.len() - 1] {
            assert!(rx.decode(true, 320, 256, 0, &key.data[..n]).is_err());
        }
        rgb[0] = 1;
        tx.submit_framed(&rgb, ROOM, false, &mut NoVideo)?;
        rgb[1] = 2;
        let delta = tx.submit_framed(&rgb, ROOM, false, &mut NoVideo)?.unwrap();
        assert!(rx.decode(false, 320, 256, 0, &delta.data).is_err());
        let mut tx = Sender::new(Session::new(2, Size::new(256, 320)?, 30, None)?);
        let key = tx.submit_framed(&rgb, ROOM, false, &mut NoVideo)?.unwrap();
        assert_eq!(
            rx.decode(true, 256, 320, 0, &key.data)?[..4],
            [0, 0, 256, 320]
        );
        assert_eq!(&rx.pixels()[..4], &[1, 2, 0, 255]);
        Ok(())
    }
}
