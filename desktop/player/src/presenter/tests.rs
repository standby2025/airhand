use super::*;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GWL_STYLE, GetWindowLongW, GetWindowRect, IsWindow, MSG, PM_REMOVE,
    PeekMessageW, SendMessageW, WS_POPUP, WS_VISIBLE,
};

fn frame(value: u8) -> Frame {
    Frame::rgba(16, 8, vec![value; 16 * 8 * 4])
}

#[test]
fn only_the_latest_valid_frame_survives() {
    fn assert_traits<T: Clone + Send + Sync>() {}
    assert_traits::<Sink>();
    let sink = Sink(Arc::default());
    let first = frame(1);
    assert_eq!(
        sink.submit(first).unwrap_err().into_rgba().unwrap(),
        vec![1; 16 * 8 * 4]
    );

    sink.state().phase = Phase::Ready;
    assert!(sink.submit(frame(2)).is_ok());
    assert!(sink.clone().submit(frame(3)).is_ok());
    let mut invalid = frame(4);
    invalid.width += 1;
    assert!(sink.submit(invalid).is_err());
    assert_eq!(
        sink.next(|_, _| unreachable!())
            .unwrap()
            .unwrap()
            .into_rgba()
            .unwrap(),
        frame(3).into_rgba().unwrap()
    );
    assert!(sink.submit(frame(5)).is_ok());
    sink.stop(Phase::Closing);
    assert!(sink.next(|_, _| unreachable!()).unwrap().is_none());
    assert!(sink.submit(frame(6)).is_err());
}

fn tracked(video: &crate::Video) -> Frame {
    let now = Instant::now();
    let mut frame = frame(1);
    frame.ticket = Some(Box::new(crate::Ticket::new(
        &video.inbox,
        crate::Timing {
            header: Default::default(),
            arrived: now,
            captured: None,
            decoding: now,
            decoded: now,
        },
    )));
    frame
}

#[test]
fn replacement_occlusion_and_failed_present_cannot_inflate_fps() -> Result<()> {
    use windows::Win32::Foundation::{E_FAIL, S_FALSE};
    let sink = Sink(Arc::default());
    sink.state().phase = Phase::Ready;
    let (tx, rx) = std::sync::mpsc::channel();
    let video = crate::Video::start(
        0,
        false,
        |_| unreachable!(),
        move || tx.send(()).unwrap(),
        |_| {},
    )?;
    assert!(sink.submit(tracked(&video)).is_ok());
    assert!(sink.submit(tracked(&video)).is_ok());
    assert_eq!(
        sink.draw(
            sink.next(|_, _| unreachable!())?.unwrap(),
            |_| Ok(false),
            || S_FALSE
        )?,
        None
    );
    assert!(sink.draw(tracked(&video), |_| Ok(true), || E_FAIL).is_err());
    rx.recv_timeout(Duration::from_secs(2))?;
    // A refresh for an otherwise static desktop must reach the fallback.
    sink.submit(tracked(&video))
        .unwrap_err()
        .deliver_rgba(|_| true)?;
    let stats = video.sample();
    assert_eq!((stats.presented, stats.fallback, stats.dropped), (0, 1, 3));
    assert_eq!((stats.errors, stats.recovery), (1, 1));
    assert_eq!(
        (stats.fps, stats.arrival_mean_ms, stats.present_ms),
        (0., None, None)
    );
    Ok(())
}

#[test]
fn resizing_an_idle_visual_does_not_count_as_a_video_frame() -> Result<()> {
    let sink = Sink(Arc::default());
    {
        let mut state = sink.state();
        state.phase = Phase::Presented;
        state.rect = Some((12, 34, 1280, 720));
        state.resized = true;
    }
    let mut received = None;
    assert!(
        sink.next(|w, h| {
            assert!(sink.0.state.try_lock().is_ok());
            received = Some((w, h));
            sink.stop(Phase::Closing);
            Ok(())
        })?
        .is_none()
    );
    assert_eq!(received, Some((1280, 720)));
    assert_eq!(sink.last_frame_gpu(), None);
    Ok(())
}

#[test]
fn delayed_draw_after_retirement_never_presents_or_revives_the_worker() -> Result<()> {
    let sink = Sink(Arc::default());
    sink.state().phase = Phase::Ready;
    let video = crate::Video::start(0, false, |_| {}, || panic!("stale request"), |_| {})?;
    let pending = tracked(&video);
    let drawn = sink.draw(
        tracked(&video),
        |_| {
            drop(video);
            Ok(true)
        },
        || panic!("retired frame reached Present"),
    )?;
    assert_eq!(drawn, None);
    assert!(sink.submit(pending).is_err());
    assert!(sink.state().pending.is_none());
    Ok(())
}

fn pump_until(done: impl Fn() -> bool) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        ensure!(Instant::now() < deadline, "timed out pumping GUI messages");
        let mut message = MSG::default();
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    Ok(())
}

struct Parent(HWND);
impl Drop for Parent {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

#[test]
#[ignore = "requires a D3D11 display driver and a Windows GUI session"]
fn composed_video_resizes_without_waiting_for_another_frame() -> Result<()> {
    use crate::overlay::{Cutouts, Overlay};
    use windows::Win32::Graphics::Gdi::{CreateRectRgn, GetWindowRgn, RGN_ERROR};
    use windows::core::Owned;

    let parent = Parent(unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!(""),
            WS_POPUP,
            0,
            0,
            640,
            480,
            None,
            None,
            None,
            None,
        )?
    });
    let mut video = unsafe { Presenter::composited(parent.0.0 as isize)? };
    let sink = video.sink();
    video.place(10, 20, 320, 160)?;
    pump_until(|| sink.state().phase != Phase::Starting)?;
    let chain = video
        .composition_chain()
        .context("composition unavailable")?;
    assert!(sink.submit(frame(255)).is_ok());
    pump_until(|| sink.state().phase == Phase::Presented)?;
    let mask = Overlay {
        rect: [10, 10, 120, 36],
        view: [320, 160],
        radius: 16,
        grid: [8, 3],
    };
    video.overlay(
        Cutouts {
            bar: Some(mask),
            caption: None,
            panel: Some(Overlay {
                rect: [10, 54, 110, 80],
                ..mask
            }),
        },
        None,
    )?;
    let region = unsafe { Owned::new(CreateRectRgn(0, 0, 1, 1)) };
    assert_eq!(unsafe { GetWindowRgn(video.hwnd, *region) }, RGN_ERROR);
    video.place(50, 60, 160, 80)?;
    pump_until(|| {
        let mut transform = DXGI_MATRIX_3X2_F::default();
        unsafe { chain.GetMatrixTransform(&mut transform) }.is_ok()
            && transform._11 == 10.
            && transform._22 == 10.
    })?;
    assert_eq!(sink.0.presented.load(Ordering::Relaxed) >> 1, 1);
    Ok(())
}

#[test]
#[ignore = "requires a D3D11 display driver and a Windows GUI session"]
fn hidden_parent_flip_chain_lifecycle() -> Result<()> {
    // Keep the parent offscreen by omitting WS_VISIBLE; inspect the child's
    // own visibility style rather than inherited visibility.
    let parent = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!(""),
            WS_POPUP,
            0,
            0,
            640,
            480,
            None,
            None,
            None,
            None,
        )?
    };
    let mut presenter = unsafe { Presenter::new(parent.0 as isize)? };
    let sink = presenter.sink();
    let child = presenter.hwnd;
    let visible = || unsafe { GetWindowLongW(child, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0 };
    presenter.place(10, 20, 320, 160)?;
    pump_until(|| sink.state().phase != Phase::Starting)?;
    assert!(!visible());
    assert!(sink.submit(frame(255)).is_ok());
    pump_until(visible)?;
    assert_eq!(
        unsafe { SendMessageW(child, WM_NCHITTEST, None, None) }.0,
        HTTRANSPARENT as isize
    );
    presenter.hide();
    assert!(!visible());
    presenter.place(30, 40, 160, 80)?;
    assert!(visible());
    let mut rect = RECT::default();
    unsafe { GetWindowRect(child, &mut rect)? };
    assert_eq!(
        (rect.left, rect.top, rect.right, rect.bottom),
        (30, 40, 190, 120)
    );
    drop(presenter);
    assert!(!visible());
    assert!(sink.submit(frame(0)).is_err());

    // Start a fresh session before the previous worker has necessarily quit.
    let mut next = unsafe { Presenter::new(parent.0 as isize)? };
    next.place(30, 40, 160, 80)?;
    pump_until(|| unsafe { !IsWindow(Some(child)).as_bool() })?;
    assert_eq!(
        unsafe { GetWindowLongW(next.hwnd, GWL_STYLE) } as u32 & WS_VISIBLE.0,
        0
    );
    unsafe { DestroyWindow(parent)? };
    assert!(next.sink().submit(frame(1)).is_err());
    assert!(next.place(0, 0, 16, 8).is_err());
    Ok(())
}

#[test]
#[ignore = "requires FFmpeg NVENC, D3D11 and MF HEVC/AV1 video extensions"]
fn codec_switches_retain_dxva_surfaces_on_a_real_flip_chain() -> Result<()> {
    use crate::Pipeline;
    use airhand_proto::{media::VideoHeader, session::Codec};
    let parent = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!(""),
            WS_POPUP,
            0,
            0,
            640,
            480,
            None,
            None,
            None,
            None,
        )?
    };
    let mut presenter = unsafe { Presenter::new(parent.0 as isize)? };
    presenter.place(0, 0, 640, 360)?;
    let sink = presenter.sink();
    pump_until(|| sink.state().phase != Phase::Starting)?;
    let mut decoder = Pipeline::new(true);
    let mut count = 0;
    for (codec, width, height) in [
        (Codec::H264, 1920, 1080),
        (Codec::H265, 1920, 1080),
        (Codec::AV1, 1920, 1080),
        (Codec::H264, 1280, 720),
    ] {
        let packets = super::benchmark::stream(codec, width, height)?;
        for (i, data) in packets.iter().take(10).enumerate() {
            let h = VideoHeader {
                codec,
                width,
                height,
                key: i == 0,
                capture_us: count * 16_667,
                ..Default::default()
            };
            let frame = decoder.decode(h, data)?.context("missing frame")?;
            ensure!(
                frame.is_gpu(),
                "no DXVA surface for {codec:?} {width}x{height} frame {i}"
            );
            ensure!(
                sink.submit(frame).is_ok(),
                "presenter rejected {codec:?} {width}x{height} frame {i}"
            );
            count += 1;
            pump_until(|| sink.0.presented.load(Ordering::Relaxed) >> 1 == count)?;
            assert_eq!(
                sink.last_frame_gpu(),
                Some(true),
                "CPU fallback for {codec:?}"
            );
        }
    }
    drop(presenter);
    pump_until(|| sink.state().phase == Phase::Finished)?;
    unsafe { DestroyWindow(parent)? };
    Ok(())
}

#[test]
#[ignore = "requires a D3D11 GUI session with four simultaneous DXVA decoders"]
fn four_stream_workers_share_a_device_not_a_mailbox() -> Result<()> {
    use crate::Video;
    use airhand_proto::{MAX_STREAMS, media::VideoHeader};
    use openh264::{encoder::Encoder, formats::YUVBuffer};
    use std::sync::atomic::AtomicBool;

    let parent = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!(""),
            WS_POPUP,
            0,
            0,
            1280,
            720,
            None,
            None,
            None,
            None,
        )?
    };
    let mut sessions = Vec::new();
    let failed = Arc::new(AtomicBool::new(false));
    for stream in 0..MAX_STREAMS {
        let mut presenter = unsafe { Presenter::new(parent.0 as isize)? };
        presenter.place(
            i32::from(stream % 2) * 640,
            i32::from(stream / 2) * 360,
            640,
            360,
        )?;
        let sink = presenter.sink();
        let errors = failed.clone();
        let recover = failed.clone();
        let video = Video::start(
            stream,
            true,
            move |frame| {
                if !frame.is_gpu() || sink.submit(frame).is_err() {
                    errors.store(true, Ordering::Relaxed);
                }
            },
            move || recover.store(true, Ordering::Relaxed),
            |_| {},
        )?;
        sessions.push((presenter, video));
    }
    pump_until(|| {
        sessions
            .iter()
            .all(|(p, _)| p.sink.state().phase == Phase::Ready)
    })?;
    let mut encoder = Encoder::new()?;
    for seq in 0..12 {
        let mut pixels = vec![128; 640 * 360 * 3 / 2];
        pixels[..640 * 360].fill(32 + seq as u8 * 8);
        let bytes = encoder
            .encode(&YUVBuffer::from_vec(pixels, 640, 360))?
            .to_vec();
        for (stream, (_, video)) in sessions.iter().enumerate() {
            let header = VideoHeader {
                stream: stream as u8,
                seq,
                width: 640,
                height: 360,
                key: seq == 0,
                capture_us: u64::from(seq) * 16_667,
                ..Default::default()
            };
            let mut packet = header.encode().to_vec();
            packet.extend_from_slice(&bytes);
            video.submit(header, packet);
        }
        pump_until(|| {
            failed.load(Ordering::Relaxed)
                || sessions.iter().all(|(p, _)| {
                    p.sink.0.presented.load(Ordering::Relaxed) >> 1 == u64::from(seq + 1)
                })
        })?;
        ensure!(
            !failed.load(Ordering::Relaxed),
            "lost or software frame at {seq}"
        );
        assert!(
            sessions
                .iter()
                .all(|(p, _)| p.sink.last_frame_gpu() == Some(true))
        );
    }
    let children: Vec<_> = sessions.iter().map(|(p, _)| p.hwnd).collect();
    drop(sessions);
    pump_until(|| {
        children
            .iter()
            .all(|&child| unsafe { !IsWindow(Some(child)).as_bool() })
    })?;
    unsafe { DestroyWindow(parent)? };
    Ok(())
}

#[derive(Clone, Copy, Debug)]
struct Resources {
    handles: u32,
    user: u32,
    gdi: u32,
    private_bytes: usize,
    working_set: usize,
}

fn resources() -> Result<Resources> {
    use windows::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Threading::{
        GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetGuiResources, GetProcessHandleCount,
    };
    let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let mut memory = PROCESS_MEMORY_COUNTERS_EX {
        cb: size,
        ..Default::default()
    };
    let mut handles = 0;
    // Only this synthetic test process; no enumeration or external handles.
    unsafe {
        let process = GetCurrentProcess();
        GetProcessHandleCount(process, &mut handles)?;
        K32GetProcessMemoryInfo(process, (&raw mut memory).cast(), size).ok()?;
        Ok(Resources {
            handles,
            user: GetGuiResources(process, GR_USEROBJECTS),
            gdi: GetGuiResources(process, GR_GDIOBJECTS),
            private_bytes: memory.PrivateUsage,
            working_set: memory.WorkingSetSize,
        })
    }
}

#[test]
#[ignore = "D3D11 + MF hardware stress: run alone with --ignored --test-threads=1 --nocapture"]
fn repeated_create_close_releases_handles_and_memory() -> Result<()> {
    use crate::Video;
    use airhand_proto::media::VideoHeader;
    use openh264::{encoder::Encoder, formats::YUVBuffer};

    let parent = Parent(unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!(""),
            WS_POPUP,
            0,
            0,
            640,
            360,
            None,
            None,
            None,
            None,
        )?
    });
    // One locally generated IDR. No display capture, input or external media.
    let mut encoder = Encoder::new()?;
    let idr = encoder
        .encode(&YUVBuffer::from_vec(vec![128; 640 * 360 * 3 / 2], 640, 360))?
        .to_vec();
    let cycle = |seq: u32| -> Result<()> {
        let mut presenter = unsafe { Presenter::new(parent.0.0 as isize)? };
        let child = presenter.hwnd;
        let renderer = Arc::downgrade(&presenter.sink.0);
        presenter.place(0, 0, 640, 360)?;
        pump_until(|| presenter.sink.state().phase != Phase::Starting)?;
        let sink = presenter.sink();
        let video = Video::start(
            0,
            true,
            move |f| {
                let _ = sink.submit(f);
            },
            || {},
            |_| {},
        )?;
        let decoder = Arc::downgrade(&video.inbox);
        let header = VideoHeader {
            width: 640,
            height: 360,
            capture_us: u64::from(seq) * 16_667,
            key: true,
            seq,
            ..Default::default()
        };
        let mut packet = header.encode().to_vec();
        packet.extend_from_slice(&idr);
        let now = Instant::now();
        video.submit_at(
            header,
            packet.clone(),
            now,
            Some(now - Duration::from_millis(5)),
        );
        pump_until(|| presenter.sink.last_frame_gpu().is_some())?;
        assert_eq!(presenter.sink.last_frame_gpu(), Some(true));
        let sample = video.sample();
        assert_eq!(
            (sample.submitted, sample.decoded, sample.presented),
            (1, 1, 1)
        );
        assert!(sample.capture_mean_ms.unwrap() >= sample.arrival_mean_ms.unwrap() + 4.99);
        assert!(sample.present_ms.is_some());
        // Alternate dropping while the next decode is pending, and while the
        // presenter may still own the last reference to a leased surface.
        video.submit(header, packet);
        if seq.is_multiple_of(2) {
            drop(video);
            drop(presenter);
        } else {
            drop(presenter);
            drop(video);
        }
        pump_until(|| {
            renderer.strong_count() == 0
                && decoder.strong_count() == 0
                && unsafe { !IsWindow(Some(child)).as_bool() }
        })?;
        ensure!(
            CHILDREN.with_borrow(|m| m.is_empty()),
            "orphaned video child"
        );
        Ok(())
    };

    const WARM: u32 = 6;
    let count = std::env::var("AIRHAND_STRESS_CYCLES")
        .ok()
        .map(|value| value.parse::<u32>())
        .transpose()?
        .unwrap_or(48);
    ensure!((48..=10_000).contains(&count), "expected 48..10000 cycles");
    for seq in 0..WARM {
        cycle(seq)?;
    }
    let before = resources()?;
    println!("after warmup: {before:?}");
    for n in 1..=count {
        cycle(WARM + n)?;
        if n % (count / 4) == 0 || n == count {
            println!("after {n} create/close cycles: {:?}", resources()?);
        }
    }
    let after = resources()?;
    let growth = |a: usize, b: usize| b as i64 - a as i64;
    println!(
        "delta handles={} user={} gdi={} private_bytes={} working_set={}",
        i64::from(after.handles) - i64::from(before.handles),
        i64::from(after.user) - i64::from(before.user),
        i64::from(after.gdi) - i64::from(before.gdi),
        growth(before.private_bytes, after.private_bytes),
        growth(before.working_set, after.working_set),
    );
    // Allow driver caching/noise but catch per-cycle leaks. Working set is
    // diagnostic only; paging can change it independently of allocations.
    ensure!(
        after.handles <= before.handles + 16,
        "kernel handles grew: {before:?} -> {after:?}"
    );
    ensure!(
        after.user <= before.user + 2 && after.gdi <= before.gdi + 2,
        "GUI resources grew: {before:?} -> {after:?}"
    );
    ensure!(
        after.private_bytes <= before.private_bytes + 64 * 1024 * 1024,
        "private bytes grew: {before:?} -> {after:?}"
    );
    Ok(())
}
