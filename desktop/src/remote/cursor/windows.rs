//! The D3D child returns HTTRANSPARENT on the parent's UI thread. Override
//! WM_SETCURSOR on that parent, never the window class or system cursors.
use super::{Bitmap, MAX_STREAMS, VideoRect, Window, contains};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject, HBITMAP,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::GetCapture;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyCursor, GetCursor, HCURSOR, HTCLIENT, ICONINFO, IDC_ARROW,
    LoadCursorW, SetCursor, WM_CANCELMODE, WM_KILLFOCUS, WM_MOUSEMOVE, WM_NCDESTROY, WM_SETCURSOR,
};

struct Dib(HBITMAP);

impl Drop for Dib {
    fn drop(&mut self) {
        let _ = unsafe { DeleteObject(self.0.into()) };
    }
}

pub(super) struct Handle(HCURSOR);
pub(super) type Icon = Rc<Handle>;

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { DestroyCursor(self.0) };
        }
    }
}

fn make(bitmap: &Bitmap) -> Option<Icon> {
    let (w, h) = bitmap.pixels.dimensions();
    if bitmap.pixels.pixels().all(|p| p[3] == 0) {
        // A fully transparent color bitmap would fall back to the legacy
        // AND/XOR mask. Use a null cursor instead, without touching ShowCursor.
        return Some(Rc::new(Handle(HCURSOR::default())));
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let bgra = bitmap.bgra();
    // SAFETY: the top-down 32-bit DIB has tightly packed w*h*4 storage.
    // CreateIconIndirect copies both bitmaps before their guards are dropped.
    unsafe {
        let color = Dib(CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?);
        if bits.is_null() {
            return None;
        }
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits.cast(), bgra.len());
        // WORD-aligned monochrome AND mask, also meaningful to legacy
        // renderers that ignore the alpha channel in the color bitmap.
        let stride = w.div_ceil(16) * 2;
        let mut mask = vec![0u8; (h * stride) as usize];
        for (x, y, pixel) in bitmap.pixels.enumerate_pixels() {
            if pixel[3] == 0 {
                mask[(y * stride + x / 8) as usize] |= 0x80 >> (x % 8);
            }
        }
        let mask = CreateBitmap(w as i32, h as i32, 1, 1, Some(mask.as_ptr().cast()));
        if mask.is_invalid() {
            return None;
        }
        let mask = Dib(mask);
        let cursor = CreateIconIndirect(&ICONINFO {
            fIcon: false.into(),
            xHotspot: u32::from(bitmap.hot[0]),
            yHotspot: u32::from(bitmap.hot[1]),
            hbmColor: color.0,
            hbmMask: mask.0,
        })
        .ok()?;
        Some(Rc::new(Handle(HCURSOR(cursor.0))))
    }
}

// Never lend a Rust view pointer to Win32. The subclass id identifies a
// weak entry on this UI thread even during reentrant destruction/HWND reuse.
thread_local! {
    static WINDOWS: RefCell<HashMap<usize, Weak<Region>>> = RefCell::default();
}

struct Region {
    hwnd: HWND,
    rects: Cell<([Option<VideoRect>; MAX_STREAMS as usize], f32)>,
    exclusion: Cell<[Option<VideoRect>; 2]>,
    icon: RefCell<Icon>,
    applied: Cell<Option<HCURSOR>>,
}

impl Region {
    fn apply(&self) -> bool {
        let (tiles, scale) = self.rects.get();
        if crate::gaming::pointer(self.hwnd).is_some_and(|p| {
            contains(&tiles, scale, p) && !contains(&self.exclusion.get(), scale, p)
        }) {
            let cursor = self.icon.borrow().0;
            unsafe { SetCursor((!cursor.is_invalid()).then_some(cursor)) };
            self.applied.set(Some(cursor));
            true
        } else {
            self.restore();
            false
        }
    }

    fn restore(&self) {
        if let Some(applied) = self.applied.take()
            && unsafe { GetCursor() } == applied
        {
            unsafe { SetCursor(LoadCursorW(None, IDC_ARROW).ok()) };
        }
    }
}

#[derive(Default)]
pub(super) struct Pointer(Option<Rc<Region>>);

impl Pointer {
    pub(super) fn make(&mut self, _: &Window, bitmap: &Bitmap) -> Option<Icon> {
        make(bitmap)
    }

    pub(super) fn set(
        &mut self,
        window: &Window,
        tiles: &[Option<VideoRect>],
        icon: &Icon,
        exclusion: [Option<VideoRect>; 2],
    ) {
        let Some(RawWindowHandle::Win32(win)) = HasWindowHandle::window_handle(window)
            .ok()
            .map(|handle| handle.as_raw())
        else {
            self.clear();
            return;
        };
        let hwnd = HWND(win.hwnd.get() as _);
        let rects = (
            std::array::from_fn(|i| tiles.get(i).copied().flatten()),
            window.scale_factor(),
        );
        if let Some(region) = &self.0
            && region.hwnd == hwnd
        {
            region.rects.set(rects);
            region.exclusion.set(exclusion);
            // Keep the old cursor alive until it has been deselected.
            let _old = region.icon.replace(icon.clone());
            region.apply();
            return;
        }
        self.clear();
        let region = Rc::new(Region {
            hwnd,
            rects: Cell::new(rects),
            exclusion: Cell::new(exclusion),
            icon: RefCell::new(icon.clone()),
            applied: Cell::new(None),
        });
        let id = Rc::as_ptr(&region) as usize;
        if unsafe { SetWindowSubclass(hwnd, Some(cursor_proc), id, 0) }.as_bool() {
            WINDOWS.with_borrow_mut(|map| map.insert(id, Rc::downgrade(&region)));
            region.apply();
            self.0 = Some(region);
        }
    }

    pub(super) fn clear(&mut self) {
        if let Some(region) = self.0.take() {
            let id = Rc::as_ptr(&region) as usize;
            if WINDOWS.with_borrow_mut(|map| map.remove(&id)).is_some() {
                let _ = unsafe { RemoveWindowSubclass(region.hwnd, Some(cursor_proc), id) };
                region.restore();
            }
        }
    }
}

impl Drop for Pointer {
    fn drop(&mut self) {
        self.clear();
    }
}

unsafe extern "system" fn cursor_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    if let Some(region) = WINDOWS.with_borrow(|map| map.get(&id).and_then(Weak::upgrade))
        && region.hwnd == hwnd
    {
        match msg {
            WM_SETCURSOR if lp.0 as u32 & 0xffff == HTCLIENT && region.apply() => {
                return LRESULT(1);
            }
            // Windows suppresses WM_SETCURSOR during captured button drags.
            WM_MOUSEMOVE if unsafe { GetCapture() } == hwnd => {
                region.apply();
            }
            WM_KILLFOCUS | WM_CANCELMODE | WM_MOUSELEAVE => region.restore(),
            WM_NCDESTROY => {
                WINDOWS.with_borrow_mut(|map| map.remove(&id));
                let _ = unsafe { RemoveWindowSubclass(hwnd, Some(cursor_proc), id) };
                region.restore();
            }
            _ => {}
        }
    }
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}
