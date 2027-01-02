//! One stop event per agent launch. Session 0 holds the only signalling
//! handle; the agent watches both the event and the service process.
use super::Owned;
use anyhow::{Context, Result, bail, ensure};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, WAIT_FAILED, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CreateEventW, INFINITE, OpenEventW, OpenProcess, PROCESS_SYNCHRONIZE,
    SYNCHRONIZATION_SYNCHRONIZE, WaitForMultipleObjects,
};
use windows::core::HSTRING;

fn name(id: u128) -> HSTRING {
    HSTRING::from(format!(r"Global\Airhand.Agent.Stop.{id:032x}"))
}

pub(super) fn create(id: u128) -> Result<Owned> {
    let name = name(id);
    // Default service DACL, non-inheritable, manual reset: a stop requested
    // before the agent finishes starting must still be observable.
    let event = Owned(unsafe { CreateEventW(None, true, false, &name) }?);
    ensure!(
        unsafe { GetLastError() } != ERROR_ALREADY_EXISTS,
        "stop event already exists"
    );
    Ok(event)
}

pub(super) fn open(args: &[String]) -> Result<Option<[Owned; 2]>> {
    if args.is_empty() {
        return Ok(None); // Standalone debug invocation.
    }
    let [flag, id, parent, pid] = args else {
        bail!("incomplete service arguments");
    };
    ensure!(
        flag == "--stop-event" && parent == "--parent" && id.len() == 32,
        "invalid service arguments"
    );
    let name = name(u128::from_str_radix(id, 16)?);
    let event = Owned(
        unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, &name) }
            .context("open service stop event")?,
    );
    let process = Owned(
        unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid.parse()?) }
            .context("open service process")?,
    );
    Ok(Some([event, process]))
}

pub(super) async fn wait(handles: Option<[Owned; 2]>) -> Result<()> {
    let Some(handles) = handles else {
        return std::future::pending().await;
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    // If the tray exits first, the wait thread ends with the agent process.
    std::thread::Builder::new()
        .name("airhand-service-stop".into())
        .spawn(move || {
            let raw = handles.each_ref().map(|h| h.0);
            let result = unsafe { WaitForMultipleObjects(&raw, false, INFINITE) };
            let outcome = if result == WAIT_FAILED {
                Err(std::io::Error::last_os_error().into())
            } else if result.0.wrapping_sub(WAIT_OBJECT_0.0) < raw.len() as u32 {
                Ok(())
            } else {
                Err(anyhow::anyhow!(
                    "unexpected service wait result: {result:?}"
                ))
            };
            let _ = tx.send(outcome);
        })?;
    rx.await.context("service wait thread stopped")?
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::WAIT_TIMEOUT;
    use windows::Win32::System::Threading::{SetEvent, WaitForSingleObject};

    #[tokio::test]
    async fn independent_wait_only_handles_observe_an_early_stop() -> Result<()> {
        let id = rand::random::<u128>();
        let args = [
            "--stop-event".into(),
            format!("{id:032x}"),
            "--parent".into(),
            std::process::id().to_string(),
        ];
        assert!(open(&args[..2]).is_err());
        assert!(open(&args).is_err());
        let signal = create(id)?;
        assert!(create(id).is_err());
        let handles = open(&args)?.unwrap();
        unsafe {
            assert!(SetEvent(handles[0].0).is_err());
            assert_eq!(WaitForSingleObject(handles[0].0, 0), WAIT_TIMEOUT);
            SetEvent(signal.0)?;
        }
        let late = open(&args)?;
        drop(signal);
        tokio::time::timeout(std::time::Duration::from_secs(2), wait(late)).await??;
        assert_eq!(
            unsafe { WaitForSingleObject(handles[0].0, 0) },
            WAIT_OBJECT_0
        );
        Ok(())
    }
}
