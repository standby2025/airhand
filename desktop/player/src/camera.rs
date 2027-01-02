//! Opt-in controller webcam. The caller owns the permission/generation check
//! and keeps this handle only while the matching host camera is streaming.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows_core::{HRESULT, Ref, implement, w};

use crate::windows::Runtime;

mod frame;
use frame::{Frame, HEIGHT, WIDTH};

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const SIZE: u64 = (WIDTH as u64) << 32 | HEIGHT as u64;

pub struct Camera {
    delivery: Arc<Delivery>,
    wake: SyncSender<Event>,
    worker: thread::ThreadId,
}

impl Camera {
    /// Starts a worker, never opening the device on the caller's thread. Both
    /// callbacks should just enqueue their result and return promptly.
    pub fn start(
        send: impl Fn(Vec<u8>) + Send + Sync + 'static,
        failed: impl Fn(String) + Send + Sync + 'static,
    ) -> Result<Self> {
        let delivery = Arc::new(Delivery::default());
        let worker = delivery.clone();
        let (wake, rx) = sync_channel(1);
        let tx = wake.clone();
        let handle = thread::Builder::new()
            .name("airhand-camera".into())
            .spawn(move || {
                if let Err(err) = capture(&worker, tx, rx, send) {
                    worker.dispatch(|| failed(format!("{err:#}")));
                }
            })
            .context("starting camera thread")?;
        Ok(Self {
            delivery,
            wake,
            worker: handle.thread().id(),
        })
    }
}

#[derive(Default)]
struct Delivery {
    stopped: AtomicBool,
    dispatching: Mutex<()>,
}

impl Delivery {
    fn active(&self) -> bool {
        !self.stopped.load(Ordering::Acquire)
    }

    fn dispatch(&self, f: impl FnOnce()) {
        let _guard = self.dispatching.lock().unwrap();
        if self.active() {
            f();
        }
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.delivery.stopped.store(true, Ordering::Release);
        let _ = self.wake.try_send(Event::Stop);
        // Fence only a callback already in progress, never MF, encoding or
        // device shutdown. A callback may itself release the handle.
        if self.worker != thread::current().id() {
            drop(self.delivery.dispatching.lock());
        }
    }
}

fn capture(
    delivery: &Delivery,
    tx: SyncSender<Event>,
    rx: Receiver<Event>,
    send: impl Fn(Vec<u8>),
) -> Result<()> {
    if !delivery.active() {
        return Ok(());
    }
    let _runtime = Runtime::start()?;
    // These two delay-loaded imports aren't needed for normal playback.
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    ensure!(
        *AVAILABLE.get_or_init(|| unsafe {
            [w!("mf.dll"), w!("mfreadwrite.dll")]
                .iter()
                .all(|dll| LoadLibraryExW(*dll, None, LOAD_LIBRARY_SEARCH_SYSTEM32).is_ok())
        }),
        "Media Foundation camera support is not installed"
    );
    let camera = first_camera()?;
    if !delivery.active() {
        return Ok(());
    }
    let source = unsafe { camera.ActivateObject::<IMFMediaSource>() }
        .context("opening the first camera (check Windows camera permissions)")?;
    let _shutdown = Activated(camera);
    stream(&source, delivery, tx, rx, send)
}

// Always shut down the source before releasing it and the MF runtime, even
// if reader construction, negotiation or a caller-supplied callback fails.
struct Activated(IMFActivate);

impl Drop for Activated {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.ShutdownObject();
        }
    }
}

fn attributes(count: u32) -> Result<IMFAttributes> {
    let mut attrs = None;
    unsafe { MFCreateAttributes(&mut attrs, count)? };
    attrs.context("missing Media Foundation attributes")
}

fn first_camera() -> Result<IMFActivate> {
    unsafe {
        let attrs = attributes(1)?;
        attrs.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )?;
        let (mut devices, mut len) = (std::ptr::null_mut(), 0);
        MFEnumDeviceSources(&attrs, &mut devices, &mut len)?;
        ensure!(!devices.is_null(), "no camera found");
        // The array owns a COM reference per device. Never try a different
        // camera if the first is unavailable or is our own virtual camera.
        let list = std::slice::from_raw_parts_mut(devices, len as usize);
        let first = list.first_mut().and_then(Option::take);
        for entry in list {
            drop(entry.take());
        }
        CoTaskMemFree(Some(devices.cast()));
        let first = first.context("no camera found")?;
        let key = MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME;
        let len = first.GetStringLength(&key)? as usize;
        ensure!((1..=1024).contains(&len), "invalid camera name");
        let mut name = vec![0; len + 1];
        first.GetString(&key, &mut name, None)?;
        let name = String::from_utf16_lossy(&name[..len]);
        ensure!(
            !name.eq_ignore_ascii_case("Airhand Camera")
                && !name.eq_ignore_ascii_case("Airhand Screen"),
            "the first webcam is an Airhand virtual camera"
        );
        Ok(first)
    }
}

fn stream(
    source: &IMFMediaSource,
    delivery: &Delivery,
    tx: SyncSender<Event>,
    rx: Receiver<Event>,
    send: impl Fn(Vec<u8>),
) -> Result<()> {
    if !delivery.active() {
        return Ok(());
    }
    let frame = Arc::new(Mutex::new(Frame::new()));
    let callback: IMFSourceReaderCallback = Callback {
        tx,
        frame: frame.clone(),
    }
    .into();
    let reader = unsafe {
        let attrs = attributes(3)?;
        attrs.SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, &callback)?;
        attrs.SetUINT32(&MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN, 1)?;
        attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
        MFCreateSourceReaderFromMediaSource(source, &attrs).context("creating camera reader")?
    };
    configure(&reader).context("requesting 1280x720 camera output")?;
    frame.lock().unwrap().stride = stride(&reader)?;
    while delivery.active() {
        // Exactly one asynchronous request. Stop wakes this wait even if the
        // device never delivers its first frame. Nothing queues behind JPEG.
        unsafe { reader.ReadSample(VIDEO, 0, None, None, None, None)? };
        let event = rx.recv_timeout(Duration::from_secs(10));
        if !delivery.active() || event.is_err() {
            unsafe {
                let _ = reader.Flush(VIDEO);
            }
        }
        if !delivery.active() {
            break;
        }
        match event.context("camera did not respond")? {
            Event::Stop => break,
            Event::Skip => continue,
            Event::Error(err) => return Err(err),
            Event::Format => frame.lock().unwrap().stride = stride(&reader)?,
            Event::Ready => {
                let jpeg = frame.lock().unwrap().encode()?;
                delivery.dispatch(|| send(jpeg));
            }
        }
    }
    Ok(())
}

fn configure(reader: &IMFSourceReader) -> Result<()> {
    unsafe {
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(VIDEO, true)?;
        // Prefer native 720p30 over scaling a low-resolution default. The
        // video processor can still resize cameras with no such mode.
        let mut best = None;
        let mut index = 0;
        while let Ok(ty) = reader.GetNativeMediaType(VIDEO, index) {
            index += 1;
            if ty.GetUINT64(&MF_MT_FRAME_SIZE).ok() != Some(SIZE) {
                continue;
            }
            let rate = ty.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
            let fps = (rate >> 32) * 1000 / (rate as u32).max(1) as u64;
            let delta = fps.abs_diff(30_000);
            if best.as_ref().is_none_or(|(d, _)| delta < *d) {
                best = Some((delta, ty));
            }
            if delta == 0 {
                break;
            }
        }
        if let Some((_, ty)) = best {
            let _ = reader.SetCurrentMediaType(VIDEO, None, &ty);
        }
        let ty = MFCreateMediaType()?;
        ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        ty.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        ty.SetUINT64(&MF_MT_FRAME_SIZE, SIZE)?;
        ty.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1 << 32 | 1)?;
        reader.SetCurrentMediaType(VIDEO, None, &ty)?;
    }
    Ok(())
}

fn stride(reader: &IMFSourceReader) -> Result<i32> {
    unsafe {
        let ty = reader.GetCurrentMediaType(VIDEO)?;
        ensure!(
            ty.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_RGB32
                && ty.GetUINT64(&MF_MT_FRAME_SIZE)? == SIZE,
            "camera did not supply 1280x720 RGB32"
        );
        Ok(match ty.GetUINT32(&MF_MT_DEFAULT_STRIDE) {
            Ok(pitch) => pitch as i32,
            Err(_) => MFGetStrideForBitmapInfoHeader(MFVideoFormat_RGB32.data1, WIDTH.into())?,
        })
    }
}

enum Event {
    Stop,
    Skip,
    Format,
    Ready,
    Error(anyhow::Error),
}

// Copy into one reusable buffer. Neither an MF interface nor a locked
// mapping crosses threads, and the MF work queue never encodes or sends.
#[implement(IMFSourceReaderCallback)]
struct Callback {
    tx: SyncSender<Event>,
    frame: Arc<Mutex<Frame>>,
}

impl Callback {
    fn read(&self, status: HRESULT, flags: u32, sample: Option<&IMFSample>) -> Result<Event> {
        status.ok().context("reading camera sample")?;
        if flags & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0) as u32 != 0 {
            bail!("camera stream ended");
        }
        if flags
            & (MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0
                | MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED.0) as u32
            != 0
        {
            return Ok(Event::Format);
        }
        let Some(sample) = sample else {
            return Ok(Event::Skip);
        };
        let mut frame = self
            .frame
            .lock()
            .map_err(|_| anyhow::anyhow!("camera stopped"))?;
        // Allow for copy/scheduling jitter on a nominal 30 Hz source.
        // Frame::encode advances the deadline, so this cannot accumulate.
        if Instant::now() + Duration::from_millis(2) < frame.next {
            return Ok(Event::Skip);
        }
        frame.copy(sample)?;
        Ok(Event::Ready)
    }
}

impl IMFSourceReaderCallback_Impl for Callback_Impl {
    fn OnReadSample(
        &self,
        status: HRESULT,
        _: u32,
        flags: u32,
        _: i64,
        sample: Ref<IMFSample>,
    ) -> windows_core::Result<()> {
        let event = self
            .read(status, flags, sample.as_ref())
            .unwrap_or_else(Event::Error);
        let _ = self.tx.try_send(event);
        Ok(())
    }

    fn OnFlush(&self, _: u32) -> windows_core::Result<()> {
        Ok(())
    }

    fn OnEvent(&self, _: u32, event: Ref<IMFMediaEvent>) -> windows_core::Result<()> {
        if let Some(event) = event.as_ref()
            && let Err(err) = unsafe { event.GetStatus() }.and_then(|status| status.ok())
        {
            let _ = self.tx.try_send(Event::Error(err.into()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
