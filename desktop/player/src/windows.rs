//! Synchronous Media Foundation transforms (including their DXVA paths).
//! Airhand sends one complete Annex B or AV1 OBU access unit per sample.

use std::mem::ManuallyDrop;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use airhand_proto::session::Codec;
use anyhow::{Context, Result, bail, ensure};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows_core::{GUID, Interface, w};

use crate::Frame;

mod nv12;
pub(crate) use nv12::GpuFrame;
use nv12::Output;

/// Balanced on the decode thread, including if opening the transform fails.
pub(crate) struct Runtime;

impl Runtime {
    pub(crate) fn start() -> Result<Self> {
        // The desktop binary delay-loads mfplat. Don't invoke the import thunk
        // on Windows N/KN without the Media Feature Pack.
        static AVAILABLE: OnceLock<bool> = OnceLock::new();
        unsafe {
            ensure!(
                *AVAILABLE.get_or_init(|| {
                    LoadLibraryExW(w!("mfplat.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).is_ok()
                }),
                "Media Foundation is not installed"
            );
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .context("initializing COM for video decode")?;
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
                CoUninitialize();
                return Err(e).context("MFStartup");
            }
        }
        Ok(Self)
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

/// MF and the flip chain must use the *same device*, not just the same
/// adapter. Keep only a weak cache so closing the last session releases it.
pub(crate) fn device() -> Result<Arc<ID3D11Device>> {
    static DEVICE: Mutex<Weak<ID3D11Device>> = Mutex::new(Weak::new());
    let mut slot = DEVICE.lock().unwrap();
    if let Some(device) = slot.upgrade()
        && unsafe { device.GetDeviceRemovedReason() }.is_ok()
    {
        return Ok(device);
    }
    unsafe {
        let (mut device, mut context) = (None, None);
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
        let device = Arc::new(device.context("missing D3D11 device")?);
        // The MFT can use its own worker threads even for synchronous ProcessInput.
        let mt: ID3D11Multithread = context.context("missing D3D11 context")?.cast()?;
        let _ = mt.SetMultithreadProtected(true);
        *slot = Arc::downgrade(&device);
        Ok(device)
    }
}

struct Manager {
    _manager: IMFDXGIDeviceManager,
    _device: Arc<ID3D11Device>,
}

fn device_manager(transform: &IMFTransform) -> Result<Manager> {
    unsafe {
        ensure!(
            transform.GetAttributes()?.GetUINT32(&MF_SA_D3D11_AWARE)? != 0,
            "decoder does not support D3D11"
        );
        let device = device()?;
        let (mut token, mut manager) = (0, None);
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager = manager.context("missing DXGI device manager")?;
        manager.ResetDevice(device.as_ref(), token)?;
        transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
        Ok(Manager {
            _manager: manager,
            _device: device,
        })
    }
}

fn subtype(codec: Codec) -> Result<GUID> {
    match codec {
        Codec::H264 => Ok(MFVideoFormat_H264),
        Codec::H265 => Ok(MFVideoFormat_HEVC),
        Codec::AV1 => Ok(MFVideoFormat_AV1),
        _ => bail!("unsupported MF input format {codec:?}"),
    }
}

fn create_transform(codec: Codec) -> Result<IMFTransform> {
    unsafe {
        if codec == Codec::H264 {
            return Ok(CoCreateInstance(
                &CLSID_MSH264DecoderMFT,
                None,
                CLSCTX_INPROC_SERVER,
            )?);
        }
        // Store HEVC/AV1 extensions register by media type. Do not assume
        // the class ID of a particular extension version or use async MFTs.
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: subtype(codec)?,
        };
        let (mut list, mut len) = (std::ptr::null_mut(), 0);
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            None,
            &mut list,
            &mut len,
        )?;
        if !list.is_null() {
            // The array is CoTaskMem-owned, each element owns a COM reference.
            let mut found = None;
            for entry in std::slice::from_raw_parts_mut(list, len as usize) {
                if let Some(activate) = entry.take()
                    && found.is_none()
                {
                    found = activate.ActivateObject::<IMFTransform>().ok();
                }
            }
            CoTaskMemFree(Some(list.cast()));
            if let Some(transform) = found {
                return Ok(transform);
            }
        }
        bail!("no synchronous {codec:?} decoder installed")
    }
}

pub(crate) fn supported(codec: Codec) -> bool {
    // GPUI's UI thread uses a single-threaded COM apartment.
    std::thread::spawn(move || Decoder::new(codec, 1280, 720, true).is_ok())
        .join()
        .unwrap_or(false)
}

pub(crate) struct Decoder {
    codec: Codec,
    pub(crate) output_pts: Option<i64>,
    #[cfg(test)]
    pub(crate) delimiters: usize,
    transform: IMFTransform,
    output: Output,
    manager: Option<Manager>,
    gpu: bool,
    // Fields drop in declaration order: release all COM objects before shutdown.
    _runtime: Runtime,
}

impl Decoder {
    pub(crate) fn new(codec: Codec, width: u16, height: u16, gpu: bool) -> Result<Self> {
        Self::open(codec, width, height, gpu, true)
    }

    fn open(codec: Codec, width: u16, height: u16, gpu: bool, d3d11: bool) -> Result<Self> {
        ensure!(
            crate::valid_size(width.into(), height.into()),
            "invalid {codec:?} dimensions {width}x{height}"
        );
        let runtime = Runtime::start()?;
        unsafe {
            let transform = create_transform(codec)?;
            // Same property as CODECAPI_AVLowLatencyMode. Without it the decoder
            // may hold the last screen update indefinitely on a static desktop.
            transform
                .GetAttributes()?
                .SetUINT32(&MF_LOW_LATENCY, 1)
                .context("enabling low-latency decoding")?;
            // Attach before negotiating types. MF can also decode to system memory.
            let manager = if d3d11 {
                device_manager(&transform)
                    .inspect_err(|e| tracing::debug!("MF D3D11 decoding unavailable: {e:#}"))
                    .ok()
            } else {
                None
            };
            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &subtype(codec)?)?;
            input.SetUINT64(
                &MF_MT_FRAME_SIZE,
                (u64::from(width) << 32) | u64::from(height),
            )?;
            input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            transform
                .SetInputType(0, &input, 0)
                .context("MF compressed video input")?;
            let output = Output::negotiate(&transform)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self {
                codec,
                output_pts: None,
                #[cfg(test)]
                delimiters: 0,
                transform,
                output,
                gpu: gpu && manager.is_some(),
                manager,
                _runtime: runtime,
            })
        }
    }

    pub(crate) fn decode(&mut self, data: &[u8], pts_us: u64) -> Result<Option<Frame>> {
        let sample = input_sample(data, pts_us)?;
        self.output_pts = None;
        let mut newest = None;
        match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
            Err(e) if e.code() == MF_E_NOTACCEPTING => {
                self.pull(&mut newest)?;
                unsafe { self.transform.ProcessInput(0, &sample, 0) }
                    .context("retrying video input")?;
            }
            result => result.context("submitting video input")?,
        }
        self.pull(&mut newest)?;
        // The Store AV1 MFT can occasionally keep a complete temporal unit
        // until the next input even in low-latency mode. A temporal delimiter
        // (OBU type 2, explicit zero payload length) supplies that boundary
        // without a second picture, replaying a delta or draining the DPB.
        if self.codec == Codec::AV1 && newest.is_none() {
            #[cfg(test)]
            {
                self.delimiters += 1;
            }
            let delim = input_sample(&[0x12, 0], pts_us.saturating_add(1))?;
            unsafe { self.transform.ProcessInput(0, &delim, 0) }
                .context("AV1 temporal boundary")?;
            self.pull(&mut newest)?;
        }
        // A transform can accept a new input but only return an earlier
        // picture. Never present it under the new packet's seq and timings.
        if let Some(pts) = self.output_pts {
            ensure!(u64::try_from(pts) == Ok(pts_us * 10), "stale MF picture");
        }
        Ok(newest)
    }

    /// Drain pending output, not the stream: COMMAND_DRAIN would end prediction
    /// between access units. In a burst only the last display frame is useful.
    fn pull(&mut self, newest: &mut Option<Frame>) -> Result<()> {
        for _ in 0..16 {
            let mut out = MFT_OUTPUT_DATA_BUFFER {
                pSample: ManuallyDrop::new(self.output.sample.clone()),
                ..Default::default()
            };
            let mut status = 0;
            let result = unsafe {
                self.transform
                    .ProcessOutput(0, std::slice::from_mut(&mut out), &mut status)
            };
            // windows-rs leaves both COM references to the caller, even on errors.
            let sample = ManuallyDrop::into_inner(out.pSample);
            drop(ManuallyDrop::into_inner(out.pEvents));
            match result {
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // The SPS can change the surface dimensions, aperture and stride.
                    self.output = Output::negotiate(&self.transform)?;
                }
                Err(e) => return Err(e).context("decoding video output"),
                Ok(()) => {
                    let no_sample = MFT_OUTPUT_DATA_BUFFER_NO_SAMPLE.0 as u32;
                    if out.dwStatus & no_sample != no_sample
                        && let Some(sample) = sample
                    {
                        self.output_pts = unsafe { sample.GetSampleTime() }.ok();
                        *newest = Some(self.output.read(sample, self.gpu)?);
                    }
                }
            }
        }
        bail!("video decoder did not return to accepting input")
    }
}

fn input_sample(data: &[u8], pts_us: u64) -> Result<IMFSample> {
    ensure!(!data.is_empty(), "empty video access unit");
    let length = u32::try_from(data.len())?;
    let pts = i64::try_from(pts_us.saturating_mul(10)).context("invalid video timestamp")?;
    unsafe {
        let buffer = MFCreateMemoryBuffer(length)?;
        let mut ptr = std::ptr::null_mut();
        buffer.Lock(&mut ptr, None, None)?;
        // This freshly allocated buffer has exactly `length` writable bytes.
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(length)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(pts)?;
        Ok(sample)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if self.manager.is_some() {
                let _ = self
                    .transform
                    .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
            }
        }
    }
}

#[cfg(test)]
mod tests;
