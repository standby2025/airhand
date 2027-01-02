//! 被控端的虚拟 UVC 摄像头：只在会话请求转发时接收控制端的 MJPEG。
//! 与控制端的 [`super::screen`] 共用插拔和状态检测，但两台设备可以同时使用。

use airhand_proto::session::CameraState;
use bytes::Bytes;
use tokio::sync::watch;

pub const SUPPORTED: bool = cfg!(any(windows, target_os = "linux"));

pub struct Camera {
    pub generation: u32,
    state: watch::Receiver<CameraState>,
    frames: std::sync::mpsc::SyncSender<Bytes>,
}

impl Camera {
    pub fn push(&self, data: Bytes) {
        if *self.state.borrow() == CameraState::Streaming {
            // 不等 USB，至多有一帧在等工作线程。
            let _ = self.frames.try_send(data);
        }
    }

    pub async fn changed(&mut self) -> CameraState {
        match self.state.changed().await {
            Ok(()) => *self.state.borrow_and_update(),
            Err(_) => CameraState::Failed,
        }
    }

    pub fn open(generation: u32) -> Result<Self, CameraState> {
        #[cfg(any(windows, target_os = "linux"))]
        return usb::open(generation);
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let _ = generation;
            Err(CameraState::Unsupported)
        }
    }
}

pub async fn changed(device: &mut Option<Camera>) -> CameraState {
    match device {
        Some(camera) => camera.changed().await,
        None => std::future::pending().await,
    }
}

#[cfg(any(windows, target_os = "linux"))]
pub(super) mod usb {
    use super::*;
    use airhand_dock::{BackendKind, CameraConfig, ErrorKind, VideoFormat};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::sync_channel;
    use std::time::Duration;

    // 不让另一个会话顶掉正在共享的内容，也不允许大量开关请求并发插设备。
    static WEBCAM: AtomicBool = AtomicBool::new(false);
    pub(crate) static SCREEN: AtomicBool = AtomicBool::new(false);
    struct Slot(&'static AtomicBool);

    impl Slot {
        fn acquire(in_use: &'static AtomicBool) -> Result<Self, CameraState> {
            if in_use.swap(true, Ordering::AcqRel) {
                return Err(CameraState::Busy);
            }
            Ok(Self(in_use))
        }
    }

    impl Drop for Slot {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }

    pub(super) fn open(generation: u32) -> Result<Camera, CameraState> {
        let config = CameraConfig::default()
            .product("Airhand Camera")
            .serial("AIRHANDCAMERA1")
            .format(VideoFormat::Mjpeg)
            .size(1280, 720)
            .fps(30);
        let (frames, rx) = sync_channel::<Bytes>(1);
        let state = start(&WEBCAM, config, move |camera, reading, tx| {
            if let Ok(data) = rx.recv_timeout(Duration::from_millis(80))
                && reading
                && !tx.is_closed()
            {
                // 来自网络的数据，再由 dock 检查 JPEG 的帧头、尺寸和上限；坏帧不进设备。
                let _ = camera.write(&data);
            }
            Ok(())
        })?;
        Ok(Camera {
            generation,
            frames,
            state,
        })
    }

    /// 只在工作线程插拔设备。接收端丢弃后停止供图，拔掉设备才释放该方向的名额。
    pub(crate) fn start(
        in_use: &'static AtomicBool,
        config: CameraConfig,
        feed: impl FnMut(&airhand_dock::Camera, bool, &watch::Sender<CameraState>) -> anyhow::Result<()>
        + Send
        + 'static,
    ) -> Result<watch::Receiver<CameraState>, CameraState> {
        let slot = Slot::acquire(in_use)?;
        let (tx, state) = watch::channel(CameraState::Available);
        std::thread::Builder::new()
            .name("airhand-usb-camera".into())
            .spawn(move || {
                let _slot = slot;
                if !tx.is_closed()
                    && let Err(state) = run(config, &tx, feed)
                {
                    tx.send_replace(state);
                }
            })
            .map_err(|_| CameraState::Failed)?;
        Ok(state)
    }

    fn failed(e: airhand_dock::Error) -> CameraState {
        tracing::warn!("can't plug a USB camera: {e}");
        match e.kind() {
            ErrorKind::BackendUnavailable | ErrorKind::DriverIncompatible => CameraState::NoDriver,
            ErrorKind::PermissionDenied | ErrorKind::Unsupported => CameraState::NoPermission,
            _ => CameraState::Failed,
        }
    }

    fn run(
        config: CameraConfig,
        tx: &watch::Sender<CameraState>,
        mut feed: impl FnMut(
            &airhand_dock::Camera,
            bool,
            &watch::Sender<CameraState>,
        ) -> anyhow::Result<()>,
    ) -> Result<(), CameraState> {
        let dock = super::super::dock::get().map_err(failed)?;
        if dock.backend() == BackendKind::Uinput {
            return Err(CameraState::NoPermission);
        }
        let camera = airhand_dock::Camera::with_config(config).map_err(failed)?;
        if tx.is_closed() {
            return Ok(());
        }
        let plugged = dock.plug(&camera).map_err(failed)?;
        let mut last = None;
        let result = loop {
            if tx.is_closed() {
                break Ok(());
            }
            if !plugged.is_connected() {
                break Err(CameraState::Failed);
            }
            let reading = camera.is_streaming();
            if last != Some(reading) {
                // 摄像头重开会重新采集；静止的桌面可能永远没有下一帧。
                if !reading && camera.config().format == VideoFormat::Mjpeg {
                    camera.clear();
                }
                tx.send_replace(if reading {
                    CameraState::Streaming
                } else {
                    CameraState::Ready
                });
                last = Some(reading);
            }
            if let Err(e) = feed(&camera, reading, tx) {
                tracing::warn!("can't feed a USB camera: {e:#}");
                break Err(CameraState::Failed);
            }
        };
        camera.clear();
        result
    }

    #[test]
    fn each_camera_has_its_own_exclusive_slot_until_the_worker_exits() {
        let slot = Slot::acquire(&WEBCAM).unwrap();
        let screen = Slot::acquire(&SCREEN).unwrap();
        assert!(matches!(Slot::acquire(&WEBCAM), Err(CameraState::Busy)));
        assert!(matches!(Slot::acquire(&SCREEN), Err(CameraState::Busy)));
        drop(slot);
        assert!(Slot::acquire(&WEBCAM).is_ok());
        assert!(matches!(Slot::acquire(&SCREEN), Err(CameraState::Busy)));
        drop(screen);
        assert!(Slot::acquire(&SCREEN).is_ok());
    }
}
