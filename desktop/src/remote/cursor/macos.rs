//! AppKit cursors are drawn above both a backing layer and Metal sublayers.
use super::{Bitmap, VideoRect, Window};
use objc2::{AnyThread, rc::Retained};
use objc2_app_kit::{NSBitmapImageRep, NSCursor, NSDeviceRGBColorSpace, NSImage};
use objc2_foundation::{NSPoint, NSSize};

pub(super) type Icon = Retained<NSCursor>;

#[derive(Default)]
pub(super) struct Pointer(Option<Icon>);

impl Pointer {
    pub(super) fn make(&mut self, w: &Window, bitmap: &Bitmap) -> Option<Icon> {
        let (width, height) = bitmap.pixels.dimensions();
        let stride = (4 * width) as isize;
        // SAFETY: null planes ask AppKit to allocate and own a packed,
        // premultiplied RGBA buffer. Never borrow the source past this copy.
        let rep = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(), std::ptr::null_mut(), width as isize, height as isize,
                8, 4, true, false, NSDeviceRGBColorSpace, stride, 32,
            )?
        };
        let dst = rep.bitmapData();
        let bytes = bitmap.pixels.as_raw();
        if dst.is_null()
            || rep.bytesPerRow() != stride
            || rep.bytesPerPlane() < bytes.len() as isize
        {
            return None;
        }
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len()) };
        // NSCursor sizes and top-left hotspots are in points, not backing pixels.
        let scale = f64::from(w.scale_factor());
        let size = NSSize::new(f64::from(width) / scale, f64::from(height) / scale);
        let [x, y] = bitmap.hot.map(|p| f64::from(p) / scale);
        rep.setSize(size);
        let image = NSImage::initWithSize(NSImage::alloc(), size);
        image.addRepresentation(&rep);
        Some(NSCursor::initWithImage_hotSpot(
            NSCursor::alloc(),
            &image,
            NSPoint::new(x, y),
        ))
    }

    pub(super) fn set(&mut self, _: &Window, _: &[Option<VideoRect>], icon: &Icon) {
        if !std::ptr::eq(&*NSCursor::currentCursor(), &**icon) {
            icon.set();
        }
        self.0 = Some(icon.clone());
    }

    pub(super) fn clear(&mut self) {
        if let Some(icon) = self.0.take()
            && std::ptr::eq(&*NSCursor::currentCursor(), &*icon)
        {
            NSCursor::arrowCursor().set();
        }
    }
}

impl Drop for Pointer {
    fn drop(&mut self) {
        self.clear();
    }
}
