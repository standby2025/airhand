//! The visible rectangle, coded frame and D3D surface need not be the same
//! size. In particular, UV starts after *all* the padded Y rows, not at 1080.

use std::ptr::null_mut;

use anyhow::{Context, Result, anyhow, ensure};
use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Media::MediaFoundation::*;
use windows_core::Interface;
use yuvutils_rs::{YuvBiPlanarImage, YuvConversionMode, YuvRange, YuvStandardMatrix};

use crate::{Frame, Pixels};

pub(super) struct Output {
    /// Reuse caller-owned output storage. With DXVA the transform supplies samples.
    pub(super) sample: Option<IMFSample>,
    layout: Layout,
    packed_uv: Vec<u8>,
}

#[derive(Clone, Copy)]
struct Layout {
    rows: u32,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    range: YuvRange,
    matrix: YuvStandardMatrix,
}

/// The sample, not the texture reference, prevents the MFT from recycling
/// the decoder's array slice before VideoProcessorBlt has been submitted.
#[derive(Clone)]
pub(crate) struct GpuFrame {
    sample: IMFSample,
    layout: Layout,
    pub(crate) texture: ID3D11Texture2D,
    pub(crate) slice: u32,
    pub(crate) size: (u32, u32),
}

// MF's DXGI samples are free-threaded. Cloning a lease holds a reference
// to an immutable decoder output; no mapped pointer crosses threads.
unsafe impl Send for GpuFrame {}

impl GpuFrame {
    pub(crate) fn into_rgba(self) -> Result<Vec<u8>> {
        let mut out = Output {
            sample: None,
            layout: self.layout,
            packed_uv: Vec::new(),
        };
        out.read(self.sample, false)?.into_rgba()
    }

    pub(crate) fn aperture(&self) -> (u32, u32, u32, u32) {
        let l = self.layout;
        (l.x, l.y, l.width, l.height)
    }

    pub(crate) fn color(&self) -> DXGI_COLOR_SPACE_TYPE {
        match (self.layout.range, self.layout.matrix) {
            (YuvRange::Full, YuvStandardMatrix::Bt601) => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601,
            (YuvRange::Limited, YuvStandardMatrix::Bt601) => {
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601
            }
            (YuvRange::Full, YuvStandardMatrix::Bt2020) => {
                DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P2020
            }
            (YuvRange::Limited, YuvStandardMatrix::Bt2020) => {
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P2020
            }
            (YuvRange::Full, _) => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
            _ => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
        }
    }
}

impl Output {
    pub(super) fn negotiate(transform: &IMFTransform) -> Result<Self> {
        unsafe {
            let mut chosen = None;
            for index in 0..128 {
                let ty = transform
                    .GetOutputAvailableType(0, index)
                    .context("no NV12 output from the video decoder")?;
                if ty.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                    if let Ok(size) = ty.GetUINT64(&MF_MT_FRAME_SIZE) {
                        ensure!(
                            crate::valid_size((size >> 32) as u32, size as u32),
                            "invalid proposed NV12 dimensions"
                        );
                    }
                    chosen = Some(ty);
                    break;
                }
            }
            let ty = chosen.context("too many MF decoder formats")?;
            transform
                .SetOutputType(0, &ty, 0)
                .context("MF NV12 output")?;
            let ty = transform.GetOutputCurrentType(0)?;
            let size = ty.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let (columns, rows) = ((size >> 32) as u32, size as u32);
            ensure!(
                crate::valid_size(columns, rows),
                "invalid NV12 dimensions {columns}x{rows}"
            );
            let (x, y, width, height) = aperture(&ty).unwrap_or((0, 0, columns, rows));
            ensure!(
                x % 2 == 0 && y % 2 == 0 && x + width <= columns && y + height <= rows,
                "invalid display aperture"
            );
            let range = match ty.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE) {
                Ok(r) if r == MFNominalRange_0_255.0 as u32 => YuvRange::Full,
                _ => YuvRange::Limited,
            };
            let matrix = match ty.GetUINT32(&MF_MT_YUV_MATRIX) {
                Ok(m) if m == MFVideoTransferMatrix_BT601.0 as u32 => YuvStandardMatrix::Bt601,
                Ok(m) if m == MFVideoTransferMatrix_BT2020_10.0 as u32 => YuvStandardMatrix::Bt2020,
                _ => YuvStandardMatrix::Bt709,
            };
            let info = transform.GetOutputStreamInfo(0)?;
            let provides =
                MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0;
            let sample = if info.dwFlags & provides as u32 != 0 {
                None
            } else {
                // Give the system-memory decoder an explicit NV12 layout, not
                // a byte buffer: the pitch can differ from the coded width.
                let sample = MFCreateSample()?;
                let buffer = MFCreate2DMediaBuffer(columns, rows, MFVideoFormat_NV12.data1, false)?;
                sample.AddBuffer(&buffer)?;
                Some(sample)
            };
            Ok(Self {
                sample,
                layout: Layout {
                    rows,
                    x,
                    y,
                    width,
                    height,
                    range,
                    matrix,
                },
                packed_uv: Vec::new(),
            })
        }
    }

    pub(super) fn read(&mut self, sample: IMFSample, gpu: bool) -> Result<Frame> {
        unsafe {
            let buffer = sample.GetBufferByIndex(0)?;
            let rows = if let Ok(dxgi) = buffer.cast::<IMFDXGIBuffer>() {
                let mut raw = null_mut();
                dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
                ensure!(!raw.is_null(), "missing NV12 texture");
                // GetResource transfers a reference to exactly this interface.
                let texture = ID3D11Texture2D::from_raw(raw);
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                texture.GetDesc(&mut desc);
                let Layout {
                    x,
                    y,
                    width,
                    height,
                    ..
                } = self.layout;
                ensure!(
                    desc.Format == DXGI_FORMAT_NV12
                        && desc.Width >= x + width
                        && desc.Height >= y + height,
                    "invalid DXVA surface"
                );
                if gpu && self.sample.is_none() && desc.MipLevels == 1 {
                    let slice = dxgi.GetSubresourceIndex()?;
                    ensure!(slice < desc.ArraySize, "invalid DXVA array slice");
                    return Ok(Frame {
                        width,
                        height,
                        ticket: None,
                        pixels: Pixels::Gpu(GpuFrame {
                            sample,
                            layout: self.layout,
                            texture,
                            slice,
                            size: (desc.Width, desc.Height),
                        }),
                    });
                }
                desc.Height
            } else {
                self.layout.rows
            };
            let surface: IMF2DBuffer2 = buffer.cast().context("expected a 2D NV12 buffer")?;
            let (mut first, mut start) = (null_mut(), null_mut());
            let (mut pitch, mut length) = (0, 0);
            // Read-only lock lets MF do the GPU readback without uploading
            // the surface again on Unlock2D.
            surface.Lock2DSize(
                MF2DBuffer_LockFlags_Read,
                &mut first,
                &mut pitch,
                &mut start,
                &mut length,
            )?;
            let valid = !start.is_null() && isize::try_from(length).is_ok();
            let result = if valid && first == start && pitch > 0 {
                // Lock2DSize guarantees `length` readable bytes until Unlock2D.
                self.rgba(
                    std::slice::from_raw_parts(start, length as usize),
                    pitch as u32,
                    rows,
                )
            } else {
                Err(anyhow!("expected top-down NV12"))
            };
            surface.Unlock2D()?;
            result
        }
    }

    fn rgba(&mut self, data: &[u8], stride: u32, rows: u32) -> Result<Frame> {
        let Layout {
            x,
            y,
            width,
            height,
            range,
            matrix,
            ..
        } = self.layout;
        let uv_stride = width.next_multiple_of(2);
        ensure!(
            stride >= x + uv_stride && rows >= y + height,
            "NV12 surface smaller than the display aperture"
        );
        let luma = stride.checked_mul(rows).context("invalid NV12 pitch")?;
        let y_plane = data
            .get((y * stride + x) as usize..)
            .and_then(|y| y.get(..(height * stride) as usize))
            .context("short NV12 luma")?;
        let uv = data
            .get(luma as usize..)
            .and_then(|uv| uv.get((y / 2 * stride) as usize..))
            .and_then(|uv| uv.get(..(height.div_ceil(2) * stride) as usize))
            .context("short NV12 chroma")?;
        // yuvutils-rs 0.8 accepts a padded Y plane, but requires tightly
        // packed chroma. Only copy the smaller plane, and only if needed.
        let uv_plane = if stride == uv_stride {
            uv
        } else {
            self.packed_uv.clear();
            self.packed_uv
                .reserve((uv_stride * height.div_ceil(2)) as usize);
            for row in uv.chunks_exact(stride as usize) {
                self.packed_uv
                    .extend_from_slice(&row[x as usize..(x + uv_stride) as usize]);
            }
            &self.packed_uv
        };
        let image = YuvBiPlanarImage {
            y_plane,
            y_stride: stride,
            uv_plane,
            uv_stride,
            width,
            height,
        };
        let mut rgba = vec![0; (width * height * 4) as usize];
        yuvutils_rs::yuv_nv12_to_rgba(
            &image,
            &mut rgba,
            width * 4,
            range,
            matrix,
            YuvConversionMode::Balanced,
        )
        .map_err(|e| anyhow!("NV12 conversion: {e:?}"))?;
        Ok(Frame::rgba(width, height, rgba))
    }
}

fn aperture(ty: &IMFMediaType) -> Option<(u32, u32, u32, u32)> {
    for key in [MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_GEOMETRIC_APERTURE] {
        let mut bytes = [0; size_of::<MFVideoArea>()];
        let mut length = 0;
        // MFVideoArea is a C struct of integer fields stored as an unaligned blob.
        if unsafe { ty.GetBlob(&key, &mut bytes, Some(&mut length)) }.is_ok()
            && length as usize == bytes.len()
        {
            let area = unsafe { bytes.as_ptr().cast::<MFVideoArea>().read_unaligned() };
            if area.Area.cx > 0 && area.Area.cy > 0 {
                return Some((
                    area.OffsetX.value.try_into().ok()?,
                    area.OffsetY.value.try_into().ok()?,
                    area.Area.cx as u32,
                    area.Area.cy as u32,
                ));
            }
        }
    }
    None
}

#[test]
fn offset_aperture_checks_both_planes() -> Result<()> {
    let mut output = Output {
        sample: None,
        layout: Layout {
            rows: 4,
            x: 2,
            y: 2,
            width: 4,
            height: 2,
            range: YuvRange::Limited,
            matrix: YuvStandardMatrix::Bt709,
        },
        packed_uv: Vec::new(),
    };
    let mut bytes = [0; 48]; // 8-byte pitch, four Y rows followed by two UV rows
    bytes[18..22].fill(235);
    bytes[26..30].fill(235);
    bytes[42..46].fill(128);
    assert_eq!(output.rgba(&bytes, 8, 4)?.into_rgba()?, [255; 32]);
    assert!(output.rgba(&bytes[..45], 8, 4).is_err());
    assert!(output.rgba(&bytes, 5, 4).is_err());
    assert!(output.rgba(&bytes, 8, 3).is_err());
    Ok(())
}
