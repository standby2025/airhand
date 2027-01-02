//! XRender color cursors belong to the session's X11 window. Under native
//! Wayland GPUI owns the wl_pointer and enter serial; don't touch XWayland.
use super::{Bitmap, VideoRect, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::OnceCell;
use std::rc::Rc;
use x11rb::connection::Connection;
use x11rb::protocol::render::{ConnectionExt as _, Directformat, PictType, PictureWrapper};
use x11rb::protocol::xproto::{
    ChangeWindowAttributesAux, ConnectionExt as _, CursorWrapper, GcontextWrapper, ImageFormat,
    ImageOrder, PixmapWrapper,
};
use x11rb::rust_connection::RustConnection;

pub(super) type Icon = CursorWrapper<Rc<RustConnection>>;

struct Display {
    conn: Rc<RustConnection>,
    window: u32,
    format: u32,
}

impl Display {
    fn open(w: &Window) -> Option<Self> {
        let window = match HasWindowHandle::window_handle(w).ok()?.as_raw() {
            RawWindowHandle::Xcb(x) => x.window.get(),
            RawWindowHandle::Xlib(x) => u32::try_from(x.window).ok()?,
            _ => return None,
        };
        let (conn, _) = x11rb::connect(None).ok()?;
        let version = conn.render_query_version(0, 8).ok()?.reply().ok()?;
        if (version.major_version, version.minor_version) < (0, 5) {
            return None;
        }
        let argb = Directformat {
            alpha_shift: 24,
            red_shift: 16,
            green_shift: 8,
            blue_shift: 0,
            alpha_mask: 255,
            red_mask: 255,
            green_mask: 255,
            blue_mask: 255,
        };
        let formats = conn.render_query_pict_formats().ok()?.reply().ok()?;
        let format = formats
            .formats
            .iter()
            .find(|f| f.type_ == PictType::DIRECT && f.depth == 32 && f.direct == argb)?
            .id;
        Some(Self {
            conn: Rc::new(conn),
            window,
            format,
        })
    }

    fn icon(&self, bitmap: &Bitmap) -> Option<Icon> {
        let conn = self.conn.as_ref();
        let (w, h) = bitmap.pixels.dimensions();
        let (w, h) = (w as u16, h as u16);
        let pixmap = PixmapWrapper::create_pixmap(conn, 32, self.window, w, h).ok()?;
        let gc = GcontextWrapper::create_gc(conn, pixmap.pixmap(), &Default::default()).ok()?;
        let mut bytes = bitmap.bgra();
        if conn.setup().image_byte_order == ImageOrder::MSB_FIRST {
            for pixel in bytes.as_chunks_mut::<4>().0 {
                pixel.reverse();
            }
        }
        // Even a 256x256 cursor can exceed a server's single-request limit.
        let stride = usize::from(w) * 4;
        let rows = (conn.setup().maximum_request_length as usize * 4).saturating_sub(24) / stride;
        if rows == 0 {
            return None;
        }
        for (i, chunk) in bytes.chunks(rows * stride).enumerate() {
            let _ = conn
                .put_image(
                    ImageFormat::Z_PIXMAP,
                    pixmap.pixmap(),
                    gc.gcontext(),
                    w,
                    (chunk.len() / stride) as u16,
                    0,
                    (i * rows) as i16,
                    0,
                    32,
                    chunk,
                )
                .ok()?;
        }
        let pic =
            PictureWrapper::create_picture(conn, pixmap.pixmap(), self.format, &Default::default())
                .ok()?;
        let id = conn.generate_id().ok()?;
        let [x, y] = bitmap.hot;
        conn.render_create_cursor(id, pic.picture(), x, y)
            .ok()?
            .check()
            .ok()?;
        Some(CursorWrapper::for_cursor(self.conn.clone(), id))
    }

    fn set(&self, cursor: u32) {
        let attrs = ChangeWindowAttributesAux::new().cursor(cursor);
        let _ = self.conn.change_window_attributes(self.window, &attrs);
        let _ = self.conn.flush();
    }
}

#[derive(Default)]
pub(super) struct Pointer {
    display: OnceCell<Option<Display>>,
    current: Option<u32>,
}

impl Pointer {
    pub(super) fn make(&mut self, w: &Window, bitmap: &Bitmap) -> Option<Icon> {
        self.display
            .get_or_init(|| Display::open(w))
            .as_ref()?
            .icon(bitmap)
    }

    pub(super) fn set(&mut self, _: &Window, _: &[Option<VideoRect>], icon: &Icon) {
        let id = icon.cursor();
        if self.current.replace(id) != Some(id)
            && let Some(Some(display)) = self.display.get()
        {
            display.set(id);
        }
    }

    pub(super) fn clear(&mut self) {
        if self.current.take().is_some()
            && let Some(Some(display)) = self.display.get()
        {
            display.set(x11rb::NONE);
        }
    }
}

impl Drop for Pointer {
    fn drop(&mut self) {
        self.clear();
    }
}
