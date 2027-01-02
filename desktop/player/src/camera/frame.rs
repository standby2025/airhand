use std::ptr::null_mut;
use std::time::{Duration, Instant};

use airhand_proto::session::MAX_CAMERA_JPEG;
use anyhow::{Context, Result, anyhow, bail, ensure};
use jpeg_encoder::{ColorType, Encoder};
use windows::Win32::Media::MediaFoundation::*;
use windows_core::Interface;

pub(super) const WIDTH: u16 = 1280;
pub(super) const HEIGHT: u16 = 720;
const ROW: usize = WIDTH as usize * 4;

pub(super) struct Frame {
    pub stride: i32,
    pub next: Instant,
    pixels: Vec<u8>,
}

impl Frame {
    pub fn new() -> Self {
        Self {
            stride: 0,
            next: Instant::now(),
            pixels: Vec::with_capacity(ROW * HEIGHT as usize),
        }
    }

    pub fn copy(&mut self, sample: &IMFSample) -> Result<()> {
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut start, mut len) = (null_mut(), 0);
            if let Ok(surface) = buffer.cast::<IMF2DBuffer2>() {
                let (mut first, mut pitch) = (null_mut(), 0);
                surface.Lock2DSize(
                    MF2DBuffer_LockFlags_Read,
                    &mut first,
                    &mut pitch,
                    &mut start,
                    &mut len,
                )?;
                // A 2D lock provides the actual pitch and the top scanline,
                // which can be at the *end* of the allocation for RGB.
                let result = if !start.is_null() && first >= start && isize::try_from(len).is_ok() {
                    let data = std::slice::from_raw_parts(start, len as usize);
                    self.pack(data, Some(first.addr() - start.addr()), pitch)
                } else {
                    Err(anyhow!("invalid camera surface"))
                };
                surface.Unlock2D()?;
                return result;
            }
            // Plain system-memory buffers start at the lowest byte; the
            // negotiated signed stride determines which row is on top.
            let mut capacity = 0;
            buffer.Lock(&mut start, Some(&mut capacity), Some(&mut len))?;
            let result = if !start.is_null() && len <= capacity && isize::try_from(len).is_ok() {
                let data = std::slice::from_raw_parts(start, len as usize);
                self.pack(data, None, self.stride)
            } else {
                Err(anyhow!("invalid camera buffer"))
            };
            buffer.Unlock()?;
            result
        }
    }

    fn pack(&mut self, data: &[u8], first: Option<usize>, stride: i32) -> Result<()> {
        let pitch = stride.unsigned_abs() as usize;
        ensure!(pitch >= ROW, "invalid RGB32 camera stride");
        let rows = pitch
            .checked_mul(HEIGHT as usize - 1)
            .context("camera pitch overflow")?;
        let start = match first {
            Some(top) if stride < 0 => top.checked_sub(rows).context("invalid top scanline")?,
            Some(top) => top,
            None => 0,
        };
        let len = rows.checked_add(ROW).context("camera frame overflow")?;
        let data = data
            .get(start..)
            .and_then(|v| v.get(..len))
            .context("truncated camera image")?;
        self.pixels.clear();
        if stride < 0 {
            for row in data.chunks(pitch).rev() {
                self.pixels.extend_from_slice(&row[..ROW]);
            }
        } else {
            for row in data.chunks(pitch) {
                self.pixels.extend_from_slice(&row[..ROW]);
            }
        }
        Ok(())
    }

    pub fn encode(&mut self) -> Result<Vec<u8>> {
        let now = Instant::now();
        let mut jpeg = Vec::with_capacity(64 * 1024);
        // Even MJPEG cameras go through MF: their compressed output can lack
        // Huffman tables. Emit a self-contained baseline JPEG every time.
        for quality in [73, 45] {
            jpeg.clear();
            Encoder::new(&mut jpeg, quality).encode(
                &self.pixels,
                WIDTH,
                HEIGHT,
                ColorType::Bgra,
            )?;
            if jpeg.len() <= MAX_CAMERA_JPEG {
                // Match the console's ~10 Mbit/s budget and the 30 fps device.
                let interval = Duration::from_nanos((jpeg.len() as u64 * 800).max(33_333_334));
                self.next = self.next.max(now) + interval;
                return Ok(jpeg);
            }
        }
        bail!("camera JPEG exceeds the protocol limit")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_padding_and_honors_the_top_scanline() {
        let mut frame = Frame::new();
        let pitch = ROW + 64;
        let last = pitch * (HEIGHT as usize - 1);
        let mut data = vec![0xcc; 16 + last + ROW];
        data[16..16 + ROW].fill(1);
        data[16 + last..].fill(2);
        frame.pack(&data, Some(16), pitch as i32).unwrap();
        assert_eq!(frame.pixels.len(), ROW * HEIGHT as usize);
        assert_eq!(frame.pixels.first(), Some(&1));
        assert_eq!(frame.pixels.last(), Some(&2));
        frame.pack(&data, Some(16 + last), -(pitch as i32)).unwrap();
        assert_eq!(frame.pixels.first(), Some(&2));
        assert_eq!(frame.pixels.last(), Some(&1));
        frame.pack(&data[16..], None, -(pitch as i32)).unwrap();
        assert_eq!(frame.pixels.first(), Some(&2));
        assert!(frame.pack(&data[17..], None, pitch as i32).is_err());
        assert!(frame.pack(&data, Some(0), -(pitch as i32)).is_err());
        assert!(frame.pack(&data, None, ROW as i32 - 1).is_err());
        assert!(frame.pack(&data, None, i32::MIN).is_err());
    }

    #[test]
    fn synthetic_noise_is_bounded_baseline_720p_with_its_own_tables() {
        let mut frame = Frame::new();
        let mut x = 1u32;
        for _ in 0..WIDTH as usize * HEIGHT as usize {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            frame.pixels.extend_from_slice(&x.to_le_bytes());
        }
        let started = Instant::now();
        let jpeg = frame.encode().unwrap();
        assert!(jpeg.len() <= MAX_CAMERA_JPEG);
        assert!(jpeg.starts_with(&[0xff, 0xd8]) && jpeg.ends_with(&[0xff, 0xd9]));
        assert!(jpeg.windows(2).any(|v| v == [0xff, 0xc4]));
        assert!(jpeg.windows(2).any(|v| v == [0xff, 0xdb]));
        // SOF0, 8 bits/component, 720 lines, 1280 columns, 3 components.
        let sof = [0xff, 0xc0, 0, 17, 8, 2, 0xd0, 5, 0, 3];
        assert!(jpeg.windows(sof.len()).any(|v| v == sof));
        assert!(frame.next >= started + Duration::from_nanos(33_333_334));
        assert!(frame.next >= started + Duration::from_nanos(jpeg.len() as u64 * 800));
    }
}
