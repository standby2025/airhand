use anyhow::{Context, Result};
use openh264::OpenH264API;
use openh264::encoder::{Encoder, EncoderConfig, FrameType, RateControlMode, VuiConfig};
use openh264::formats::YUVBuffer;

use super::Decoder;
use airhand_proto::session::Codec;

// Deliberately not macroblock aligned. Different colors at the top and bottom
// catch pitch, UV offset, cropping, orientation and RGBA/BGRA mistakes.
const WIDTH: usize = 318;
const HEIGHT: usize = 178;

fn picture(swap: bool) -> YUVBuffer {
    let pixels = WIDTH * HEIGHT;
    let mut bytes = vec![0; pixels * 3 / 2];
    let (y, chroma) = bytes.split_at_mut(pixels);
    let (u, v) = chroma.split_at_mut(pixels / 4);
    for row in 0..HEIGHT / 2 {
        let (luma, cb, cr) = if (row < HEIGHT / 4) ^ swap {
            (63, 102, 240) // BT.709 limited red
        } else {
            (32, 240, 118) // blue
        };
        y[row * 2 * WIDTH..(row + 1) * 2 * WIDTH].fill(luma);
        u[row * WIDTH / 2..(row + 1) * WIDTH / 2].fill(cb);
        v[row * WIDTH / 2..(row + 1) * WIDTH / 2].fill(cr);
    }
    YUVBuffer::from_vec(bytes, WIDTH, HEIGHT)
}

fn round_trip(mut decoder: Decoder) -> Result<()> {
    let config = EncoderConfig::new()
        .skip_frames(false)
        .rate_control_mode(RateControlMode::Off)
        .scene_change_detect(false)
        .vui(VuiConfig::bt709());
    let mut encoder = Encoder::with_api_config(OpenH264API::from_source(), config)?;
    for i in 0..4 {
        let swap = i % 2 == 1;
        let bitstream = encoder.encode(&picture(swap))?;
        let expected = if i == 0 { FrameType::IDR } else { FrameType::P };
        assert_eq!(bitstream.frame_type(), expected);
        let frame = decoder
            .decode(&bitstream.to_vec(), i * 16_667)?
            .context("decoder buffered a frame in low latency mode")?;
        assert_eq!((frame.width, frame.height), (WIDTH as u32, HEIGHT as u32));
        let rgba = frame.into_rgba()?;
        assert_eq!(rgba.len(), WIDTH * HEIGHT * 4);
        let first = &rgba[..4];
        let last = &rgba[rgba.len() - 4..];
        let (red, blue) = if swap { (last, first) } else { (first, last) };
        assert!(matches!(red, [210..=255, 0..=40, 0..=40, 255]), "{red:?}");
        assert!(matches!(blue, [0..=40, 0..=40, 210..=255, 255]), "{blue:?}");
    }
    // A new SPS changes the output type and removes the aperture padding.
    let mut white = vec![128; 512 * 256 * 3 / 2];
    white[..512 * 256].fill(235);
    let bytes = encoder
        .encode(&YUVBuffer::from_vec(white, 512, 256))?
        .to_vec();
    let resized = decoder
        .decode(&bytes, 4 * 16_667)?
        .context("missing resized IDR")?;
    assert_eq!((resized.width, resized.height), (512, 256));
    let rgba = resized.into_rgba()?;
    assert_eq!(rgba.len(), 512 * 256 * 4);
    assert!(rgba.iter().all(|&c| c >= 245));
    Ok(())
}

#[test]
fn annex_b_low_latency() -> Result<()> {
    round_trip(Decoder::new(
        Codec::H264,
        WIDTH as u16,
        HEIGHT as u16,
        true,
    )?)
}

#[test]
fn annex_b_system_memory() -> Result<()> {
    round_trip(Decoder::open(
        Codec::H264,
        WIDTH as u16,
        HEIGHT as u16,
        false,
        false,
    )?)
}

#[test]
fn invalid_dimensions_and_timestamps_are_rejected() {
    assert!(Decoder::new(Codec::H264, 0, 1080, true).is_err());
    assert!(Decoder::new(Codec::H264, u16::MAX, u16::MAX, true).is_err());
    assert!(super::input_sample(&[], 0).is_err());
    assert!(super::input_sample(&[0, 0, 1, 0x65], u64::MAX).is_err());
}
