//! A mouse-transparent video presenter. The child owns lifetime and layout;
//! pixels go to a composition visual when available, otherwise to the HWND.
//! The decoder and GUI never wait for a DXGI operation or a renderer join.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, S_OK, WPARAM,
};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_MATRIX_3X2_F, DXGI_MWA_NO_ALT_ENTER, DXGI_MWA_NO_WINDOW_CHANGES, DXGI_PRESENT,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice1, IDXGIFactory2,
    IDXGISwapChain2,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowThreadProcessId, HTTRANSPARENT,
    MA_NOACTIVATE, PostMessageW, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SWP_NOCOPYBITS, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowPos, ShowWindow, WM_APP, WM_ERASEBKGND,
    WM_MOUSEACTIVATE, WM_NCDESTROY, WM_NCHITTEST, WNDCLASSW, WS_CHILD, WS_CLIPSIBLINGS,
    WS_EX_NOACTIVATE, WS_EX_NOPARENTNOTIFY, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TRANSPARENT,
};
use windows::core::{HRESULT, Interface, PCWSTR, w};

use crate::{Frame, Pixels};

#[cfg(test)]
mod benchmark;
mod blit;
mod glass;
#[cfg(test)]
mod tests;

const CLASS: PCWSTR = w!("AirhandVideoPresenter");
const WM_RENDER_STATE: u32 = WM_APP + 0x2a1;

// Never pass a Rust pointer in a window message. Even a late notification
// only reconciles the current state of the receiving window.
thread_local! {
    static CHILDREN: RefCell<HashMap<isize, Sink>> = RefCell::default();
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Phase {
    #[default]
    Starting,
    Ready,
    Presented,
    Closing,
    Finished,
}

#[derive(Default)]
struct State {
    phase: Phase,
    destroyed: bool,
    rect: Option<(i32, i32, i32, i32)>,
    composition: Option<IDXGISwapChain2>,
    resized: bool,
    pending: Option<Frame>,
    overlay: Option<Arc<glass::Request>>,
}

#[derive(Default)]
struct Mailbox {
    state: Mutex<State>,
    wake: Condvar,
    // Written only by the presenter, never by the decoder. Low bit is the
    // actual rendering path, high bits are a monotonically increasing count.
    presented: AtomicU64,
}

/// The decoder's replaceable, one-frame slot for this session.
#[derive(Clone)]
pub struct Sink(Arc<Mailbox>);

impl Sink {
    pub fn last_frame_gpu(&self) -> Option<bool> {
        let status = self.0.presented.load(Ordering::Relaxed);
        (status != 0).then_some(status & 1 != 0)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Returns ownership for software presentation if DXGI isn't available.
    pub fn submit(&self, frame: Frame) -> Result<(), Frame> {
        // UpdateSubresource reads the entire texture. Bound the product before
        // calculating its size, even if the caller didn't use our decoder.
        if !frame.active()
            || !crate::valid_size(frame.width, frame.height)
            || matches!(&frame.pixels, Pixels::Cpu(rgba) if rgba.len() != (frame.width * frame.height * 4) as usize)
        {
            return Err(frame);
        }
        let mut state = self.state();
        if !matches!(state.phase, Phase::Ready | Phase::Presented) {
            return Err(frame);
        }
        let replaced = state.pending.replace(frame);
        drop(state);
        self.0.wake.notify_one();
        drop(replaced);
        Ok(())
    }

    fn next(&self, mut resize: impl FnMut(i32, i32) -> Result<()>) -> Result<Option<Frame>> {
        let mut state = self.state();
        while matches!(state.phase, Phase::Ready | Phase::Presented) {
            if std::mem::take(&mut state.resized)
                && let Some((_, _, w, h)) = state.rect
            {
                // Even an idle desktop must follow a window resize. Do not
                // hold the mailbox or manufacture a presented frame for it.
                drop(state);
                resize(w, h)?;
                state = self.state();
                continue;
            }
            if let Some(frame) = state.pending.take() {
                return Ok(Some(frame));
            }
            state = self.0.wake.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        Ok(None)
    }

    /// Keep the ticket separate from the pixels consumed by draw/readback.
    /// Both operations can fail after the decoder has handed ownership over.
    fn draw(
        &self,
        mut frame: Frame,
        draw: impl FnOnce(Frame) -> Result<bool>,
        present: impl FnOnce() -> HRESULT,
    ) -> Result<Option<bool>> {
        if !frame.active() {
            return Ok(None);
        }
        let start = Instant::now();
        let ticket = frame.ticket.take();
        let result = draw(frame).and_then(|gpu| -> Result<_> {
            if ticket.as_ref().is_some_and(|t| !t.active())
                || matches!(self.state().phase, Phase::Closing | Phase::Finished)
            {
                return Ok(None);
            }
            let submitted = Instant::now();
            let status = present();
            let end = Instant::now();
            status.ok()?;
            // Positive DXGI statuses (e.g. OCCLUDED) are not a presentation.
            Ok((status == S_OK).then_some((gpu, submitted, end)))
        });
        match result {
            Ok(Some((gpu, submitted, end))) => {
                if let Some(ticket) = ticket {
                    ticket.presented(start, submitted, end, gpu);
                }
                Ok(Some(gpu))
            }
            Ok(None) => Ok(None),
            Err(error) => {
                self.stop(Phase::Closing);
                if let Some(ticket) = ticket {
                    ticket.failed();
                }
                Err(error)
            }
        }
    }

    fn notify(&self, hwnd: HWND) -> Result<()> {
        // Serialize posting with WM_NCDESTROY, never target a recycled HWND.
        let state = self.state();
        if !state.destroyed {
            unsafe { PostMessageW(Some(hwnd), WM_RENDER_STATE, WPARAM(0), LPARAM(0))? };
        }
        Ok(())
    }

    fn stop(&self, phase: Phase) -> bool {
        let mut state = self.state();
        if state.phase == Phase::Finished {
            return false;
        }
        state.phase = phase;
        let overlay = state.overlay.take();
        // Only the worker tears down a pending MF lease. In particular,
        // DestroyWindow and GUI drop never release the last decoder sample.
        let pending = if phase == Phase::Finished {
            state.pending.take()
        } else {
            None
        };
        let chain = if phase == Phase::Finished {
            state.composition.take()
        } else {
            None
        };
        self.0.presented.store(0, Ordering::Relaxed);
        drop(state);
        drop(chain);
        drop(overlay);
        self.0.wake.notify_one();
        drop(pending);
        true
    }
}

/// GUI-thread owner of one session's child HWND.
pub struct Presenter {
    hwnd: HWND,
    sink: Sink,
    composed: bool,
}

impl Presenter {
    /// Creates a hidden child and starts asynchronous device initialization.
    ///
    /// # Safety
    /// `parent` must be a live HWND owned by the calling GUI thread, which
    /// must continue pumping messages while the presenter is in use.
    pub unsafe fn new(parent: isize) -> Result<Self> {
        unsafe { Self::create(parent, false) }
    }

    /// As `new`, with a flip chain for a native DirectComposition visual.
    /// The caller binds `composition_chain` once the first frame is accepted.
    ///
    /// # Safety
    /// The same lifetime and GUI-thread requirements as `new` apply.
    pub unsafe fn composited(parent: isize) -> Result<Self> {
        unsafe { Self::create(parent, true) }
    }

    pub fn composition_chain(&self) -> Option<IDXGISwapChain2> {
        self.sink.state().composition.clone()
    }

    unsafe fn create(parent: isize, composed: bool) -> Result<Self> {
        let parent = HWND(parent as _);
        let instance = HINSTANCE(unsafe { GetModuleHandleW(None)? }.0);
        let class = WNDCLASSW {
            hInstance: instance,
            lpszClassName: CLASS,
            lpfnWndProc: Some(window_proc),
            ..Default::default()
        };
        ensure!(
            unsafe { RegisterClassW(&class) != 0 || GetLastError() == ERROR_CLASS_ALREADY_EXISTS },
            "registering video window class"
        );
        let mut style = WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_NOPARENTNOTIFY;
        if composed {
            // No second backing bitmap above the GPUI layer.
            style |= WS_EX_NOREDIRECTIONBITMAP;
        }
        let hwnd = unsafe {
            CreateWindowExW(
                style,
                CLASS,
                w!(""),
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                Some(parent),
                None,
                Some(instance),
                None,
            )
        }
        .context("creating video child")?;
        // HTTRANSPARENT only passes through to windows on the same thread.
        if unsafe { GetWindowThreadProcessId(hwnd, None) != GetWindowThreadProcessId(parent, None) }
        {
            let _ = unsafe { DestroyWindow(hwnd) };
            anyhow::bail!("video child must share its parent's GUI thread");
        }

        let key = hwnd.0 as isize;
        let sink = Sink(Arc::default());
        CHILDREN.with_borrow_mut(|map| map.insert(key, sink.clone()));
        let worker = sink.clone();
        let start = std::thread::Builder::new()
            .name("airhand-present".into())
            .spawn(move || {
                let hwnd = HWND(key as _);
                // A pending lease can outlive both render() and the decoder.
                // Keep MF alive through stop() even on a draw/Present error.
                let _runtime = crate::windows::Runtime::start().ok();
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    render(hwnd, &worker, composed)
                }))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("renderer panicked")));
                if worker.stop(Phase::Finished) {
                    let _ = worker.notify(hwnd);
                }
                if let Err(error) = result {
                    tracing::warn!("D3D11 presentation stopped: {error:#}");
                }
            });
        if let Err(error) = start {
            let _ = unsafe { DestroyWindow(hwnd) };
            return Err(error.into());
        }
        Ok(Self {
            hwnd,
            sink,
            composed,
        })
    }

    pub fn sink(&self) -> Sink {
        self.sink.clone()
    }

    /// Parent-client coordinates in device pixels. DXGI stretches the source
    /// buffer to this child, so layout changes don't reallocate GPU resources.
    pub fn place(&mut self, x: i32, y: i32, width: u32, height: u32) -> Result<()> {
        if width == 0 || height == 0 {
            self.hide();
            return Ok(());
        }
        let (Ok(w), Ok(h)) = (i32::try_from(width), i32::try_from(height)) else {
            self.hide();
            anyhow::bail!("video rectangle is too large");
        };
        let rect = (x, y, w, h);
        let mut flags = SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOCOPYBITS;
        {
            let state = self.sink.state();
            if matches!(state.phase, Phase::Closing | Phase::Finished) {
                drop(state);
                self.hide();
                anyhow::bail!("video presenter stopped");
            }
            if state.rect == Some(rect) {
                return Ok(());
            }
            if state.phase == Phase::Presented {
                flags |= SWP_SHOWWINDOW;
            }
        }
        if let Err(error) = unsafe { SetWindowPos(self.hwnd, None, x, y, w, h, flags) } {
            self.hide();
            return Err(error.into());
        }
        let resize = {
            let mut state = self.sink.state();
            let resize = self.composed
                && state
                    .rect
                    .is_none_or(|(_, _, old_w, old_h)| (old_w, old_h) != (w, h));
            state.rect = Some(rect);
            state.resized |= resize;
            resize
        };
        if resize {
            self.sink.0.wake.notify_one();
        }
        Ok(())
    }

    pub fn hide(&mut self) {
        let placed = self.sink.state().rect.take().is_some();
        if placed {
            let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        }
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        self.hide();
        // DXGI can send synchronous window messages. Don't join here: destroy
        // the hidden HWND on this thread once the worker releases the chain.
        if !self.sink.stop(Phase::Closing)
            && CHILDREN.with_borrow(|map| {
                map.get(&(self.hwnd.0 as isize))
                    .is_some_and(|s| Arc::ptr_eq(&s.0, &self.sink.0))
            })
        {
            // Worker already released the chain. Don't depend on another
            // message loop turn, or destroy a window that reused our handle.
            let _ = unsafe { DestroyWindow(self.hwnd) };
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let key = hwnd.0 as isize;
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_RENDER_STATE => {
            if let Some(sink) = CHILDREN.with_borrow(|map| map.get(&key).cloned()) {
                let (phase, placed) = {
                    let state = sink.state();
                    (state.phase, state.rect.is_some())
                };
                if phase == Phase::Finished {
                    let _ = unsafe { DestroyWindow(hwnd) };
                } else if phase == Phase::Presented && placed {
                    let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
                }
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            // The parent can be closed before the Rust owner goes away.
            if let Some(sink) = CHILDREN.with_borrow_mut(|map| map.remove(&key)) {
                let mut state = sink.state();
                state.destroyed = true;
                state.rect = None;
                drop(state);
                sink.stop(Phase::Closing);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn scale_chain(chain: &IDXGISwapChain2, (w, h): (u32, u32), (vw, vh): (i32, i32)) -> Result<()> {
    let matrix = DXGI_MATRIX_3X2_F {
        _11: vw as f32 / w as f32,
        _22: vh as f32 / h as f32,
        ..Default::default()
    };
    unsafe { chain.SetMatrixTransform(&matrix)? };
    Ok(())
}

fn render(hwnd: HWND, sink: &Sink, composed: bool) -> Result<()> {
    if sink.state().phase != Phase::Starting {
        return Ok(());
    }
    let device = crate::windows::device()?;
    let mut renderer = blit::Renderer::new(&device)?;
    let dxgi: IDXGIDevice1 = device.cast()?;
    let factory: IDXGIFactory2 = unsafe { dxgi.GetAdapter()?.GetParent()? };
    use windows::Win32::System::Threading::WaitForSingleObject;
    use windows::core::Owned;
    let mut desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: 1,
        Height: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: if composed {
            DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL
        } else {
            DXGI_SWAP_EFFECT_FLIP_DISCARD
        },
        AlphaMode: DXGI_ALPHA_MODE_IGNORE,
        Flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32,
        ..Default::default()
    };
    if sink.state().phase != Phase::Starting {
        return Ok(());
    }
    let chain = unsafe {
        let create = |desc: &DXGI_SWAP_CHAIN_DESC1| {
            if composed {
                factory.CreateSwapChainForComposition(device.as_ref(), desc, None)
            } else {
                factory.CreateSwapChainForHwnd(device.as_ref(), hwnd, desc, None, None)
            }
        };
        let chain = match create(&desc) {
            Err(_) if desc.Flags != 0 => {
                desc.Flags = 0;
                dxgi.SetMaximumFrameLatency(1)?;
                create(&desc)?
            }
            result => result?,
        };
        if !composed {
            factory
                .MakeWindowAssociation(hwnd, DXGI_MWA_NO_WINDOW_CHANGES | DXGI_MWA_NO_ALT_ENTER)?;
        }
        chain
    };
    let composition = composed
        .then(|| chain.cast::<IDXGISwapChain2>())
        .transpose()?;
    {
        let mut state = sink.state();
        if state.phase != Phase::Starting {
            return Ok(());
        }
        state.composition = composition.clone();
        state.phase = Phase::Ready;
    }

    // Use independent per-chain pacing on the shared decoder device. Wait
    // *before* taking the newest frame, not in Present on its critical path.
    let ready = if desc.Flags != 0 {
        let swap: IDXGISwapChain2 = chain.cast()?;
        unsafe {
            swap.SetMaximumFrameLatency(1)?;
            let handle = swap.GetFrameLatencyWaitableObject();
            ensure!(
                !handle.is_invalid(),
                "DXGI frame latency handle unavailable"
            );
            Some(Owned::new(handle))
        }
    } else {
        None
    };
    let mut size = (desc.Width, desc.Height);
    let mut view = None;
    let mut count = 0;
    let mut sampler = glass::Sampler::default();
    loop {
        if let Some(handle) = &ready {
            // A minimized or retiring surface may not signal. Never wait
            // indefinitely, and keep decoder/UI threads free to replace/close.
            unsafe {
                let _ = WaitForSingleObject(**handle, 16);
            }
        }
        let Some(frame) = sink.next(|w, h| {
            view = Some((w, h));
            if let Some(chain) = &composition
                && count != 0
            {
                scale_chain(chain, size, (w, h))?;
            }
            Ok(())
        })?
        else {
            break;
        };
        let (w, h) = (frame.width, frame.height);
        let mut queued = None;
        let Some(gpu) = sink.draw(
            frame,
            |frame| unsafe {
                if size != (w, h) {
                    chain.ResizeBuffers(
                        0,
                        w,
                        h,
                        DXGI_FORMAT_UNKNOWN,
                        DXGI_SWAP_CHAIN_FLAG(desc.Flags as i32),
                    )?;
                    size = (w, h);
                    if let (Some(chain), Some(view)) = (&composition, view) {
                        scale_chain(chain, size, view)?;
                    }
                }
                let buffer: ID3D11Texture2D = chain.GetBuffer(0)?;
                let gpu = renderer.draw(frame, &buffer)?;
                queued = sampler.copy(sink, &buffer, (w, h));
                Ok(gpu)
            },
            || unsafe { chain.Present(0, DXGI_PRESENT(0)) },
        )?
        else {
            continue;
        };
        count += 1;
        sink.0
            .presented
            .store(count << 1 | u64::from(gpu), Ordering::Relaxed);
        if count == 1 {
            tracing::debug!(
                width = w,
                height = h,
                gpu,
                composed,
                "first D3D11 frame presented"
            );
            let mut state = sink.state();
            if state.phase != Phase::Ready {
                break;
            }
            state.phase = Phase::Presented;
            drop(state);
            sink.notify(hwnd)?;
        }
        sampler.presented(sink, queued);
    }
    Ok(())
}
