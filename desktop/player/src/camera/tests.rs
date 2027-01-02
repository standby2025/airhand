use super::*;
use windows_core::Interface;

#[test]
fn drop_wakes_an_idle_reader_and_rejects_late_results() {
    let delivery = Arc::new(Delivery::default());
    let (wake, rx) = sync_channel(1);
    let worker = delivery.clone();
    let handle = thread::spawn(move || {
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(2)),
            Ok(Event::Stop)
        ));
        worker.dispatch(|| panic!("late camera callback"));
    });
    let camera = Camera {
        delivery,
        wake,
        worker: handle.thread().id(),
    };
    drop(camera);
    handle.join().unwrap();
}

#[test]
fn cancellation_also_wins_against_a_queued_frame() {
    let delivery = Arc::new(Delivery::default());
    let (wake, rx) = sync_channel(1);
    wake.try_send(Event::Ready).unwrap();
    let camera = Camera {
        delivery: delivery.clone(),
        wake,
        worker: thread::current().id(),
    };
    delivery.dispatch(|| drop(camera));
    assert!(matches!(rx.try_recv(), Ok(Event::Ready)));
    assert!(!delivery.active());
    delivery.dispatch(|| panic!("queued frame crossed stop"));
}

#[test]
fn reader_distinguishes_ticks_format_changes_and_terminal_errors() {
    let (tx, _rx) = sync_channel(1);
    let callback = Callback {
        tx,
        frame: Arc::new(Mutex::new(Frame::new())),
    };
    let read = |flag: MF_SOURCE_READER_FLAG| callback.read(HRESULT(0), flag.0 as u32, None);
    assert!(matches!(
        read(MF_SOURCE_READERF_STREAMTICK),
        Ok(Event::Skip)
    ));
    assert!(matches!(
        read(MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED),
        Ok(Event::Format)
    ));
    assert!(read(MF_SOURCE_READERF_ENDOFSTREAM).is_err());
    assert!(read(MF_SOURCE_READERF_ERROR).is_err());
    assert!(callback.read(HRESULT(-1), 0, None).is_err());
}

#[test]
fn callback_reads_a_synthetic_mf_surface_without_opening_a_device() -> Result<()> {
    let _runtime = Runtime::start()?;
    let (tx, rx) = sync_channel(1);
    let callback: IMFSourceReaderCallback = Callback {
        tx,
        frame: Arc::new(Mutex::new(Frame::new())),
    }
    .into();
    unsafe {
        let surface =
            MFCreate2DMediaBuffer(WIDTH.into(), HEIGHT.into(), MFVideoFormat_RGB32.data1, true)?;
        let pixels = vec![0x5a; WIDTH as usize * HEIGHT as usize * 4];
        surface.cast::<IMF2DBuffer>()?.ContiguousCopyFrom(&pixels)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&surface)?;
        callback.OnReadSample(HRESULT(0), 0, 0, 0, &sample)?;
    }
    match rx.try_recv()? {
        Event::Ready => Ok(()),
        Event::Error(err) => Err(err),
        _ => bail!("synthetic frame was not copied"),
    }
}
