//! Software AV1 for the negotiated 8-bit Main (4:2:0) and High (4:4:4) streams.

use std::{borrow::Cow, ptr, slice};

use airhand_proto::{media, session::Codec};
use anyhow::{Context, Result, bail, ensure};
use libaom_sys as aom;
use yuvutils_rs::{YuvPlanarImage, YuvRange, YuvStandardMatrix};

use crate::Frame;

pub(crate) struct Decoder {
    ctx: aom::aom_codec_ctx_t,
    codec: Codec,
    width: u32,
    height: u32,
}

impl Decoder {
    pub(crate) fn new(codec: Codec, width: u16, height: u16) -> Result<Self> {
        let (width, height) = (u32::from(width), u32::from(height));
        ensure!(matches!(codec, Codec::AV1 | Codec::AV1High), "not AV1");
        ensure!(crate::valid_size(width, height), "invalid AV1 dimensions");
        let cfg = aom::aom_codec_dec_cfg_t {
            threads: std::thread::available_parallelism().map_or(1, |n| n.get().min(8) as u32),
            w: width,
            h: height,
            allow_lowbitdepth: 1,
        };
        // libaom copies cfg and fully initializes ctx on success. Only then is
        // there a live context to destroy, including if the control below fails.
        let mut ctx = std::mem::MaybeUninit::uninit();
        let ctx = unsafe {
            let status = aom::aom_codec_dec_init_ver(
                ctx.as_mut_ptr(),
                aom::aom_codec_av1_dx(),
                &cfg,
                0,
                aom::AOM_DECODER_ABI_VERSION as i32,
            );
            ensure!(status == aom::AOM_CODEC_OK, "initializing AV1: {status}");
            ctx.assume_init()
        };
        let mut decoder = Self {
            ctx,
            codec,
            width,
            height,
        };
        // cfg.w/h are hints, not allocation limits. aomdx.h specifies an
        // unsigned int pixel count, set before the first decode.
        let status = unsafe {
            aom::aom_codec_control(
                &mut decoder.ctx,
                aom::AOMD_SET_FRAME_SIZE_LIMIT as i32,
                width * height,
            )
        };
        ensure!(status == aom::AOM_CODEC_OK, "limiting AV1 size: {status}");
        Ok(decoder)
    }

    pub(crate) fn decode(&mut self, data: &[u8]) -> Result<Option<Frame>> {
        let packet = self.packet(data)?;
        // Decode is synchronous. No user pointer or borrowed packet storage
        // is needed after this call.
        let status = unsafe {
            aom::aom_codec_decode(
                &mut self.ctx,
                packet.as_ptr(),
                packet.len(),
                ptr::null_mut(),
            )
        };
        ensure!(status == aom::AOM_CODEC_OK, "decoding AV1: {status}");

        // One temporal unit per packet, with output_all_layers off. The image
        // and its planes belong to ctx; consume them before the next codec call.
        let mut iter = ptr::null();
        let Some(img) = (unsafe { aom::aom_codec_get_frame(&mut self.ctx, &mut iter).as_ref() })
        else {
            return Ok(None);
        };
        let (width, height) = (self.width, self.height);
        ensure!(
            (img.d_w, img.d_h) == (width, height) && img.w >= width && img.h >= height,
            "unexpected AV1 image dimensions"
        );
        let (format, shift) = if self.codec == Codec::AV1High {
            (aom::AOM_IMG_FMT_I444, 0)
        } else {
            (aom::AOM_IMG_FMT_I420, 1)
        };
        ensure!(
            img.fmt == format
                && img.bit_depth == 8
                && img.monochrome == 0
                && img.x_chroma_shift == shift
                && img.y_chroma_shift == shift,
            "AV1 format does not match {:?}",
            self.codec
        );
        ensure!(
            !img.img_data.is_null() && img.sz <= isize::MAX as usize,
            "invalid AV1 image buffer"
        );
        // libaom's internal frame allocator zero-initializes a single buffer
        // (including borders). yuvconfig2image exposes its base and byte size.
        let storage = unsafe { slice::from_raw_parts(img.img_data, img.sz) };
        let image = planes(img, storage)?;
        let range = match img.range {
            aom::AOM_CR_FULL_RANGE => YuvRange::Full,
            aom::AOM_CR_STUDIO_RANGE => YuvRange::Limited,
            _ => bail!("invalid AV1 color range"),
        };
        let len = (width * height * 4) as usize;
        let mut rgba = Vec::new();
        rgba.try_reserve_exact(len).context("allocating AV1 RGBA")?;
        rgba.resize(len, 0);
        if img.mc == aom::AOM_CICP_MC_IDENTITY && shift == 0 {
            yuvutils_rs::gbr_to_rgba(&image, &mut rgba, width * 4, range)?;
        } else {
            let matrix = match img.mc {
                // The desktop encoders use BT.709, including when a hardware
                // encoder omits the color description.
                aom::AOM_CICP_MC_BT_709 | aom::AOM_CICP_MC_UNSPECIFIED => YuvStandardMatrix::Bt709,
                aom::AOM_CICP_MC_BT_601 | aom::AOM_CICP_MC_BT_470_B_G => YuvStandardMatrix::Bt601,
                aom::AOM_CICP_MC_BT_2020_NCL => YuvStandardMatrix::Bt2020,
                _ => bail!("unsupported AV1 matrix {}", img.mc),
            };
            let convert = if shift == 0 {
                yuvutils_rs::yuv444_to_rgba
            } else {
                yuvutils_rs::yuv420_to_rgba
            };
            convert(&image, &mut rgba, width * 4, range, matrix)?;
        }
        Ok(Some(Frame::rgba(width, height, rgba)))
    }

    // Bound work to one frame, not an arbitrary concatenation of temporal
    // units. Check every sequence header, including later changes: libaom can
    // allocate missing references at the sequence maximum before decoding.
    fn packet<'a>(&self, data: &'a [u8]) -> Result<Cow<'a, [u8]>> {
        ensure!(
            !data.is_empty() && data.len() <= media::MAX_VIDEO_PACKET - media::HEADER_LEN,
            "invalid AV1 packet length"
        );
        let mut remaining = data;
        let mut frame = false;
        let mut filtered = None;
        // Room for individual tile groups, but not millions of empty OBUs.
        for _ in 0..1024 {
            if remaining.is_empty() || remaining[0] == 0 {
                break;
            }
            let (kind, payload, rest) = obu(remaining)?;
            let bytes = &remaining[..remaining.len() - rest.len()];
            match kind {
                aom::OBU_SEQUENCE_HEADER => {
                    ensure!(!frame && !payload.is_empty(), "invalid AV1 sequence header");
                    let profile = u8::from(self.codec == Codec::AV1High);
                    ensure!(payload[0] >> 5 == profile, "unexpected AV1 profile");
                    // All integer fields, is_annexb = 0 for low-overhead OBUs.
                    let mut info = unsafe { std::mem::zeroed::<aom::aom_codec_stream_info_t>() };
                    let status = unsafe {
                        aom::aom_codec_peek_stream_info(
                            aom::aom_codec_av1_dx(),
                            bytes.as_ptr(),
                            bytes.len(),
                            &mut info,
                        )
                    };
                    ensure!(
                        status == aom::AOM_CODEC_OK
                            && (info.w, info.h) == (self.width, self.height),
                        "invalid AV1 sequence dimensions"
                    );
                }
                aom::OBU_FRAME_HEADER | aom::OBU_FRAME => {
                    ensure!(!frame && !payload.is_empty(), "invalid AV1 frame count");
                    frame = true;
                }
                // Ancillary metadata can accumulate in libaom across invisible
                // frames. Color information lives in the sequence header.
                aom::OBU_METADATA => {
                    filtered.get_or_insert_with(|| data[..data.len() - remaining.len()].to_vec());
                    remaining = rest;
                    continue;
                }
                _ => {}
            }
            if let Some(buf) = &mut filtered {
                buf.extend_from_slice(bytes);
            }
            remaining = rest;
        }
        ensure!(
            frame && remaining.iter().all(|&b| b == 0),
            "invalid AV1 packet"
        );
        Ok(filtered.map_or(Cow::Borrowed(data), Cow::Owned))
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // The sole owner of a successfully initialized decoder.
        unsafe { aom::aom_codec_destroy(&mut self.ctx) };
    }
}

fn planes<'a>(img: &aom::aom_image_t, storage: &'a [u8]) -> Result<YuvPlanarImage<'a, u8>> {
    let plane = |i: usize, w: u32, h: u32| -> Result<(&[u8], u32)> {
        let stride = u32::try_from(img.stride[i]).context("negative AV1 stride")?;
        ensure!(stride >= w, "short AV1 stride");
        let offset = img.planes[i]
            .addr()
            .checked_sub(storage.as_ptr().addr())
            .context("invalid AV1 plane")?;
        // yuvutils 0.8 iterates complete strides, even on the last row.
        let len = stride.checked_mul(h).context("invalid AV1 pitch")? as usize;
        let bytes = storage
            .get(offset..)
            .and_then(|s| s.get(..len))
            .context("short AV1 plane")?;
        Ok((bytes, stride))
    };
    let (width, height) = (img.d_w, img.d_h);
    let cw = width.div_ceil(1 << img.x_chroma_shift);
    let ch = height.div_ceil(1 << img.y_chroma_shift);
    let (y_plane, y_stride) = plane(0, width, height)?;
    let (u_plane, u_stride) = plane(1, cw, ch)?;
    let (v_plane, v_stride) = plane(2, cw, ch)?;
    Ok(YuvPlanarImage {
        y_plane,
        u_plane,
        v_plane,
        y_stride,
        u_stride,
        v_stride,
        width,
        height,
    })
}

// AV1 §5.3: low-overhead OBUs have an optional extension and a required
// leb128 size (at most eight bytes). No allocations based on wire lengths.
fn obu(data: &[u8]) -> Result<(u8, &[u8], &[u8])> {
    let header = *data.first().context("missing OBU header")?;
    ensure!(header & 0x82 == 2, "invalid AV1 OBU header");
    let first_size_byte = 1 + usize::from(header & 4 != 0);
    let mut size = 0u64;
    for (pos, shift) in (first_size_byte..).zip((0..56).step_by(7)) {
        let byte = *data.get(pos).context("missing OBU size")?;
        size |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            let (payload, rest) = data[pos + 1..]
                .split_at_checked(size.try_into()?)
                .context("truncated AV1 OBU")?;
            return Ok((header >> 3, payload, rest));
        }
    }
    bail!("invalid AV1 OBU size")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Lossless 19x11 OBUs generated from raw planes with FFmpeg's libaom-av1
    // (-crf 0 -b:v 0 -lag-in-frames 0 -f obu). Odd sizes exercise both the
    // decoder's padded strides and rounding up subsampled chroma dimensions.
    const HIGH: &[u8] = &[
        0x12, 0x00, 0x0a, 0x0c, 0x20, 0x00, 0x00, 0x02, 0x1c, 0xa8, 0xda, 0xf9, 0x20, 0x20, 0x20,
        0x22, 0x32, 0x21, 0x10, 0x00, 0x80, 0x00, 0x51, 0xc0, 0x0b, 0x22, 0xec, 0xe7, 0xe5, 0x32,
        0x77, 0xfe, 0xeb, 0x11, 0x94, 0xf8, 0xf2, 0x38, 0xc9, 0x32, 0xe0, 0xbd, 0xe8, 0x74, 0x90,
        0xa8, 0x61, 0x02, 0x84, 0x0b, 0xed,
    ];
    const DELTA: &[u8] = &[
        0x12, 0x00, 0x32, 0x26, 0x30, 0x03, 0x80, 0x80, 0x00, 0x00, 0x7a, 0x00, 0x04, 0x00, 0xe5,
        0x1a, 0x16, 0xcc, 0x80, 0x6c, 0x11, 0x46, 0x3e, 0xd0, 0x76, 0x38, 0x9c, 0xf4, 0xbf, 0x94,
        0x69, 0xff, 0x47, 0x2a, 0x78, 0x29, 0xe0, 0x59, 0xff, 0xa8, 0x77, 0xa2,
    ];
    const MAIN: &[u8] = &[
        0x12, 0x00, 0x0a, 0x0d, 0x00, 0x00, 0x00, 0x02, 0x1c, 0xa8, 0xda, 0xf9, 0x10, 0x10, 0x10,
        0x68, 0x40, 0x32, 0x14, 0x10, 0x00, 0x80, 0x00, 0x00, 0x1f, 0x7c, 0x90, 0x79, 0xf3, 0x4b,
        0xb1, 0x84, 0xc0, 0x7e, 0xd4, 0xf4, 0x4f, 0xaa, 0x30,
    ];

    #[test]
    fn high_preserves_one_pixel_chroma_and_reference_frames() -> Result<()> {
        let mut decoder = Decoder::new(Codec::AV1High, 19, 11)?;
        let key = decoder.decode(HIGH)?.unwrap();
        let delta = decoder.decode(DELTA)?.unwrap();
        drop(decoder);
        // BT.709 limited, Y=63 throughout. Only the stroke has U=102,V=240.
        for (frame, stripe) in [(key, 1), (delta, 2)] {
            assert_eq!((frame.width, frame.height), (19, 11));
            let rgba = frame.into_rgba()?;
            assert_eq!(rgba.len(), 19 * 11 * 4);
            for (i, p) in rgba.as_chunks::<4>().0.iter().enumerate() {
                if i % 19 == stripe {
                    assert!(p[0] >= 253 && p[1] <= 2 && p[2] <= 2, "{p:?}");
                } else {
                    assert!(p[..3].iter().all(|v| v.abs_diff(55) <= 1), "{p:?}");
                }
                assert_eq!(p[3], 255);
            }
        }
        Ok(())
    }

    #[test]
    fn main_honors_full_range_bt601() -> Result<()> {
        let mut decoder = Decoder::new(Codec::AV1, 19, 11)?;
        // A metadata OBU is not required to interpret the sequence color tags.
        let data = [&MAIN[..17], &[0x2a, 0x02, 0x00, 0x80], &MAIN[17..]].concat();
        let rgba = decoder.decode(&data)?.unwrap().into_rgba()?;
        assert_eq!(rgba.len(), 19 * 11 * 4);
        for p in rgba.as_chunks::<4>().0 {
            // Y=80, U=90, V=180.
            assert!(p[0].abs_diff(153) <= 1 && p[1].abs_diff(56) <= 1 && p[2].abs_diff(13) <= 1);
            assert_eq!(p[3], 255);
        }
        Ok(())
    }

    #[test]
    fn high_identity_uses_gbr_order() -> Result<()> {
        let gbr = [
            0x12, 0x00, 0x0a, 0x0c, 0x20, 0x00, 0x00, 0x02, 0x1c, 0xa8, 0xda, 0xf9, 0x20, 0x21,
            0xa0, 0x04, 0x32, 0x13, 0x10, 0x00, 0x80, 0x00, 0x24, 0x88, 0xe2, 0x50, 0xb1, 0xe1,
            0x4c, 0xa9, 0x64, 0x4e, 0x15, 0xad, 0x68, 0x84, 0xc2,
        ];
        let mut decoder = Decoder::new(Codec::AV1High, 19, 11)?;
        let rgba = decoder.decode(&gbr)?.unwrap().into_rgba()?;
        assert_eq!(rgba, [250, 130, 12, 255].repeat(19 * 11));
        Ok(())
    }

    #[test]
    fn rejects_invalid_packets_and_format_changes() -> Result<()> {
        assert!(Decoder::new(Codec::H264, 19, 11).is_err());
        assert!(Decoder::new(Codec::AV1, 0, 11).is_err());
        assert!(Decoder::new(Codec::AV1, 8192, 8192).is_err());
        assert!(Decoder::new(Codec::AV1, 11, 19)?.decode(MAIN).is_err());
        let mut decoder = Decoder::new(Codec::AV1, 19, 11)?;
        for len in 0..MAIN.len() {
            assert!(decoder.decode(&MAIN[..len]).is_err());
        }
        assert!(decoder.decode(MAIN)?.is_some());
        assert!(decoder.decode(HIGH).is_err());
        assert!(decoder.decode(&[MAIN, MAIN].concat()).is_err());
        assert!(decoder.decode(&[0x32, 0x80, 0x80]).is_err());
        let oversized = [0x32, 0xff, 0xff, 0xff, 0xff, 0x7f];
        assert!(decoder.decode(&oversized).is_err());
        let too_many = [&[0x7a, 0].repeat(1024)[..], MAIN].concat();
        assert!(decoder.decode(&too_many).is_err());
        let main10 = [
            0x12, 0x00, 0x0a, 0x0d, 0x00, 0x00, 0x00, 0x02, 0x1c, 0xa8, 0xda, 0xf9, 0x50, 0x10,
            0x10, 0x10, 0x40, 0x32, 0x0b, 0x10, 0x00, 0x80, 0x00, 0x00, 0x1f, 0x7c, 0x8d, 0x56,
            0x6c, 0xc6,
        ];
        assert!(decoder.decode(&main10).is_err());
        Ok(())
    }
}
