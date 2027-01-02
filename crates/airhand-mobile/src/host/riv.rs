//! MediaCodec and VideoToolbox are asynchronous. Submit their access units as
//! surfaces, without reading back motion frames. Use Core on sparse captures.
use crate::riv::{codec, video};
use airhand_proto::session::{Codec, QualitySettings};
use riv_hybrid::{
    AccessUnit, Budget, FramePacket, NoVideo, Observation, Sender, Session, Size, Surface, Video,
    VideoSet,
};
use std::io;
use yuvutils_rs::{YuvBiPlanarImage, YuvConversionMode, YuvRange, YuvStandardMatrix};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Format {
    fps: u8,
    pub video: Option<Video>,
}

impl Format {
    pub fn new(q: QualitySettings, encoders: VideoSet) -> Option<Self> {
        (q.codec == Codec::Riv).then(|| Self {
            fps: q.fps,
            video: Video::negotiate(encoders, VideoSet::from_bits(q.riv_video_mask)),
        })
    }

    pub fn layer(self) -> Option<Codec> {
        self.video.map(codec)
    }
}

pub(super) fn supported(codecs: &[Codec]) -> VideoSet {
    codecs
        .iter()
        .filter_map(|&c| video(c))
        .fold(VideoSet::NONE, |set, v| set | VideoSet::only(v))
}

pub enum Pixels<'a> {
    /// glReadPixels starts with the bottom scanline.
    Gl(&'a [u8]),
    /// VideoToolbox's full-range NV12 buffer.
    Nv12 {
        y: &'a [u8],
        y_stride: u32,
        uv: &'a [u8],
        uv_stride: u32,
    },
}

impl Pixels<'_> {
    fn convert(self, size: Size, rgb: &mut Vec<u8>, scratch: &mut Vec<u8>) -> io::Result<()> {
        let (w, h) = (size.width(), size.height());
        rgb.resize(size.bytes(), 0);
        match self {
            Self::Gl(src) => {
                if src.len() != w * h * 4 {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                for (row, dst) in src.rchunks_exact(w * 4).zip(rgb.chunks_exact_mut(w * 3)) {
                    yuvutils_rs::rgba_to_rgb(row, w as u32 * 4, dst, w as u32 * 3, w as u32, 1)
                        .map_err(io::Error::other)?;
                }
            }
            Self::Nv12 {
                y,
                y_stride,
                uv,
                uv_stride,
            } => {
                if (w | h) & 1 != 0
                    || (uv_stride as usize) < w
                    || uv.len() < uv_stride as usize * (h / 2)
                {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                // yuvutils accepts padded luma but requires packed interleaved UV.
                let uv = if uv_stride as usize == w {
                    &uv[..w * h / 2]
                } else {
                    scratch.clear();
                    for row in uv.chunks_exact(uv_stride as usize).take(h / 2) {
                        scratch.extend_from_slice(&row[..w]);
                    }
                    scratch.as_slice()
                };
                let image = YuvBiPlanarImage {
                    y_plane: y,
                    y_stride,
                    uv_plane: uv,
                    uv_stride: w as u32,
                    width: w as u32,
                    height: h as u32,
                };
                yuvutils_rs::yuv_nv12_to_rgb(
                    &image,
                    rgb,
                    w as u32 * 3,
                    YuvRange::Full,
                    YuvStandardMatrix::Bt709,
                    YuvConversionMode::Balanced,
                )
                .map_err(io::Error::other)?;
            }
        }
        Ok(())
    }
}

struct Encoded(Option<AccessUnit>);

impl Surface for Encoded {
    fn rgb(&mut self) -> io::Result<&[u8]> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn video(&mut self, _: bool) -> io::Result<AccessUnit> {
        self.0.take().ok_or(io::ErrorKind::InvalidData.into())
    }
}

struct Stream {
    session: Session,
    sender: Sender,
    tick: u32,
}

impl Stream {
    fn new(format: Format, size: Size) -> io::Result<Self> {
        let session = Session::new(
            rand::random::<u64>().max(1),
            size,
            format.fps.into(),
            format.video,
        )?;
        Ok(Self {
            session,
            sender: Sender::new(session),
            tick: 0,
        })
    }

    fn matches(&self, format: Format, size: Size) -> bool {
        self.session.video() == format.video
            && self.session.fps() == format.fps as u16
            && self.session.size() == size
    }
}

#[derive(Default)]
pub(super) struct Encoder {
    stream: Option<Stream>,
    rgb: Vec<u8>,
    uv: Vec<u8>,
    screen_at: Option<u64>,
}

impl Encoder {
    /// Never allow a delayed callback to overwrite a newer desktop.
    pub fn hardware(
        &mut self,
        format: Format,
        size: Size,
        capture: u64,
        key: bool,
        config: &[u8],
        data: &[u8],
    ) -> io::Result<Option<FramePacket>> {
        if self.screen_at.is_some_and(|at| capture <= at) {
            return Ok(None);
        }
        if format.video.is_none() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if key {
            self.stream = Some(Stream::new(format, size)?);
            self.screen_at = None;
        }
        let stream = self
            .stream
            .as_mut()
            .filter(|s| self.screen_at.is_none() && s.matches(format, size))
            .ok_or(io::ErrorKind::InvalidData)?;
        let mut bytes = Vec::with_capacity(config.len() + data.len());
        bytes.extend_from_slice(config);
        bytes.extend_from_slice(data);
        let decision = stream.sender.submit_surface(
            Observation {
                size,
                base: stream.tick,
                identical: false,
                features: Default::default(),
            },
            Budget {
                refresh: 0,
                delta: 0,
            },
            &mut Encoded(Some(AccessUnit { bytes, key })),
        )?;
        stream.tick = decision.tick;
        Ok(decision.into_framed())
    }

    /// Over-budget trials call NoVideo without touching the live hardware
    /// stream. On success start a transport key, then use deltas and HOLDs.
    pub fn screen(
        &mut self,
        format: Format,
        size: Size,
        capture: u64,
        key: bool,
        kbps: u32,
        src: Pixels<'_>,
    ) -> io::Result<Option<FramePacket>> {
        src.convert(size, &mut self.rgb, &mut self.uv)?;
        let budget = Budget::from_link(kbps, format.fps.into(), 250, 0);
        let mut trial = None;
        let stream = match &mut self.stream {
            Some(s) if self.screen_at.is_some() && s.matches(format, size) => s,
            _ => trial.insert(Stream::new(format, size)?),
        };
        let packet = stream
            .sender
            .submit_framed(&self.rgb, budget, key, &mut NoVideo)?;
        if trial.is_some() {
            self.stream = trial;
        }
        self.screen_at = Some(capture);
        Ok(packet)
    }
}
