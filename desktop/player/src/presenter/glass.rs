//! Sample just the frosted areas from the RGB back buffer. Only the legacy
//! HWND path needs cutouts; composed video is always an unbroken rectangle.
use super::{Phase, Presenter, Sink};
use crate::overlay::{Cutouts, Notify, Overlay};
use anyhow::{Result, ensure};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, CreateRoundRectRgn, HRGN, RGN_DIFF, RGN_ERROR, SetWindowRgn,
};
use windows::core::Owned;

pub(super) struct Request {
    masks: [Option<Overlay>; 2],
    notify: Notify,
}

fn region(cutouts: Cutouts) -> Result<Option<Owned<HRGN>>> {
    let Some(first) = cutouts.iter().next() else {
        return Ok(None);
    };
    let [width, height] = first.view;
    ensure!(width > 0 && height > 0, "invalid video bounds");
    unsafe {
        let visible = Owned::new(CreateRectRgn(0, 0, width, height));
        ensure!(!visible.is_invalid(), "creating video region");
        for mask in cutouts.iter() {
            let [x, y, w, h] = mask.rect;
            ensure!(mask.view == first.view && w > 0 && h > 0, "invalid overlay");
            let d = mask.radius.saturating_mul(2).clamp(0, w.min(h));
            // Subtract the original shape, not a rounded intersection: when
            // straddling two children the middle of the bar must be continuous.
            let right = x.saturating_add(w);
            let bottom = y.saturating_add(h);
            let hole = Owned::new(if d == 0 {
                CreateRectRgn(x, y, right, bottom)
            } else {
                CreateRoundRectRgn(
                    x,
                    y,
                    right.saturating_add(1),
                    bottom.saturating_add(1),
                    d,
                    d,
                )
            });
            ensure!(!hole.is_invalid(), "creating toolbar region");
            ensure!(
                CombineRgn(Some(*visible), Some(*visible), Some(*hole), RGN_DIFF) != RGN_ERROR,
                "subtracting toolbar region"
            );
        }
        Ok(Some(visible))
    }
}

impl Presenter {
    pub fn overlay(&mut self, cutouts: Cutouts, notify: Option<Notify>) -> Result<()> {
        ensure!(!self.sink.state().destroyed, "video child destroyed");
        if !self.composed {
            let visible = region(cutouts)?;
            ensure!(
                unsafe { SetWindowRgn(self.hwnd, visible.as_deref().copied(), false) } != 0,
                "setting video window region"
            );
            // Only a successful SetWindowRgn transfers ownership to Windows.
            std::mem::forget(visible);
        }
        let masks = cutouts.samples();
        let request = notify
            .filter(|_| masks.iter().any(Option::is_some))
            .map(|notify| Arc::new(Request { masks, notify }));
        let old = std::mem::replace(&mut self.sink.state().overlay, request);
        drop(old);
        Ok(())
    }
}

fn current(sink: &Sink) -> Option<Arc<Request>> {
    let state = sink.0.state.try_lock().ok()?;
    let request = state.overlay.as_ref()?;
    let (_, _, w, h) = state.rect?;
    (matches!(state.phase, Phase::Ready | Phase::Presented)
        && request
            .masks
            .iter()
            .flatten()
            .all(|mask| mask.view == [w, h]))
    .then(|| request.clone())
}

struct Staging {
    context: ID3D11DeviceContext,
    texture: ID3D11Texture2D,
    size: (u32, u32),
}

// A 4K or 8K stream fitted to a small window can put millions of source
// pixels behind a 400px flyout. In that case copy just the middle scanline
// of each color-grid row. Keep the same 4 MB staging budget as the bar.
fn staging_rows(w: u32, h: u32, grid_rows: u32) -> u32 {
    let budget = 1_000_000 / w;
    if h <= budget {
        h
    } else {
        grid_rows.min(budget).clamp(1, 256)
    }
}

impl Staging {
    fn new(buffer: &ID3D11Texture2D, size: (u32, u32)) -> Option<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        unsafe {
            let device = buffer.GetDevice().ok()?;
            let context = device.GetImmediateContext().ok()?;
            let mut texture = None;
            device
                .CreateTexture2D(&desc, None, Some(&mut texture))
                .ok()?;
            Some(Self {
                context,
                texture: texture?,
                size,
            })
        }
    }

    fn read(&self, pending: &Pending) -> windows::core::Result<Vec<u8>> {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.context.Map(
                &self.texture,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut mapped),
            )?;
        }
        let [left, top] = pending.origin;
        let (width, height) = pending.frame;
        let rgba = if mapped.pData.is_null() || mapped.RowPitch < self.size.0 * 4 {
            Vec::new()
        } else {
            pending.mask.sample(width, height, |x, y| {
                let (u, v) = (x.wrapping_sub(left), y.wrapping_sub(top));
                if u >= self.size.0 || v >= pending.height {
                    return [0; 3];
                }
                let v = v * self.size.1 / pending.height;
                let offset = v as usize * mapped.RowPitch as usize + u as usize * 4;
                // The map owns all cropped rows until Unmap. Never read
                // padding or allow a pointer to outlive this closure.
                unsafe {
                    mapped
                        .pData
                        .cast::<u8>()
                        .add(offset)
                        .cast::<[u8; 3]>()
                        .read()
                }
            })
        };
        unsafe { self.context.Unmap(&self.texture, 0) };
        Ok(rgba)
    }
}

pub(super) struct Pending {
    index: usize,
    mask: Overlay,
    frame: (u32, u32),
    origin: [u32; 2],
    height: u32,
}

#[derive(Default)]
pub(super) struct Sampler {
    last: [Option<(Overlay, Instant)>; 2],
    staging: [Option<Staging>; 2],
    next: usize,
    pending: Option<Pending>,
}

impl Sampler {
    pub(super) fn copy(
        &mut self,
        sink: &Sink,
        buffer: &ID3D11Texture2D,
        frame: (u32, u32),
    ) -> Option<Pending> {
        if self.pending.as_ref().is_some_and(|p| p.frame != frame) {
            self.pending = None;
        }
        if self.pending.is_some() {
            return None;
        }
        let request = current(sink)?;
        // One copy in flight, alternating when both are due. Keep separate
        // textures so opening a differently sized panel never churns the bar.
        let (index, mask, [x, y, w, h]) =
            [self.next, 1 - self.next].into_iter().find_map(|index| {
                let mask = request.masks[index]?;
                if self.last[index]
                    .is_some_and(|(old, t)| old == mask && t.elapsed() < Duration::from_millis(120))
                {
                    return None;
                }
                let area @ [_, _, w, h] = mask.source(frame.0, frame.1)?;
                ((w, h) != frame).then_some((index, mask, area))
            })?;
        self.next = 1 - index;
        self.last[index] = Some((mask, Instant::now()));
        let staging = &mut self.staging[index];
        let rows = staging_rows(w, h, mask.grid[1]);
        if staging.as_ref().is_none_or(|s| s.size != (w, rows)) {
            *staging = Staging::new(buffer, (w, rows));
        }
        let stage = staging.as_ref()?;
        let area = D3D11_BOX {
            left: x,
            top: y,
            front: 0,
            right: x + w,
            bottom: y + h,
            back: 1,
        };
        let copy = |area: D3D11_BOX, row| unsafe {
            stage.context.CopySubresourceRegion(
                &stage.texture,
                0,
                0,
                row,
                0,
                buffer,
                0,
                Some(&area),
            );
        };
        if rows == h {
            copy(area, 0);
        } else {
            for row in 0..rows {
                let top = y + (2 * row + 1) * h / (2 * rows);
                copy(
                    D3D11_BOX {
                        top,
                        bottom: top + 1,
                        ..area
                    },
                    row,
                );
            }
        }
        Some(Pending {
            index,
            mask,
            frame,
            origin: [x, y],
            height: h,
        })
    }

    // A map is attempted only on a subsequent frame. Busy resources can
    // wait; a resize or a new toolbar position invalidates old samples.
    pub(super) fn presented(&mut self, sink: &Sink, queued: Option<Pending>) {
        let Some(pending) = std::mem::replace(&mut self.pending, queued) else {
            return;
        };
        let Some(request) = current(sink) else { return };
        if request.masks[pending.index] != Some(pending.mask) {
            return;
        }
        let Some(stage) = &self.staging[pending.index] else {
            return;
        };
        match stage.read(&pending) {
            Ok(rgba) if !rgba.is_empty() => {
                (request.notify)(pending.mask, rgba);
            }
            Err(error) if error.code() == DXGI_ERROR_WAS_STILL_DRAWING => {
                self.pending = Some(pending);
            }
            Err(_) => self.staging[pending.index] = None,
            Ok(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::PtInRegion;

    #[test]
    fn high_resolution_flyouts_keep_a_bounded_sample() {
        assert_eq!(staging_rows(800, 96, 9), 96);
        assert_eq!(staging_rows(1920, 1080, 60), 60);
        assert!(8192 * staging_rows(8192, 4320, 256) <= 1_000_000);
    }

    #[test]
    fn partial_overlap_keeps_the_original_corners() -> Result<()> {
        let bar = Overlay {
            rect: [-20, 10, 40, 20],
            view: [100, 80],
            radius: 8,
            grid: [8, 4],
        };
        let visible = region(Cutouts {
            bar: Some(bar),
            caption: Some(Overlay {
                rect: [0, 0, 100, 9],
                radius: 0,
                grid: [0; 2],
                ..bar
            }),
            panel: Some(Overlay {
                rect: [10, 38, 55, 36],
                grid: [0, 0],
                ..bar
            }),
        })?
        .unwrap();
        unsafe {
            assert!(!PtInRegion(*visible, 75, 8).as_bool());
            assert!(PtInRegion(*visible, 75, 9).as_bool());
            assert!(!PtInRegion(*visible, 0, 10).as_bool());
            assert!(!PtInRegion(*visible, 10, 20).as_bool());
            assert!(PtInRegion(*visible, 19, 10).as_bool());
            assert!(PtInRegion(*visible, 30, 20).as_bool());
            assert!(PtInRegion(*visible, 16, 34).as_bool());
            assert!(!PtInRegion(*visible, 16, 50).as_bool());
            assert!(PtInRegion(*visible, 5, 50).as_bool());
        }
        assert!(region(Cutouts::default())?.is_none());
        Ok(())
    }
}
