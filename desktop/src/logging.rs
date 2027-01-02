//! Stderr keeps the developer-selected tracing filter. File logging is a
//! separate opt-in, bounded stream, not a copy of potentially sensitive text.
use std::{
    path::Path,
    sync::{
        OnceLock,
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use airhand_paths::{lock_directory, read_regular, write_atomic};
use anyhow::{Result, ensure};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::{EnvFilter, Layer, layer::Context, prelude::*};

const HEADER: &str = "# Airhand desktop events v1\n";
const MAX_BYTES: usize = 256 * 1024;
type Message = Option<String>;
static SINK: OnceLock<SyncSender<Message>> = OnceLock::new();

struct Locations;

impl<S: Subscriber> Layer<S> for Locations {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        let Some(tx) = SINK.get() else { return };
        let meta = event.metadata();
        if *meta.level() <= Level::WARN
            && let Some(module) = meta.module_path()
            && module.starts_with("airhand")
            && module.len() <= 160
            && module
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b':'))
        {
            // No event fields, messages, span names, paths or host identifiers.
            let _ = tx.try_send(Some(format!(
                "{} {module}:{}",
                meta.level(),
                meta.line().unwrap_or(0)
            )));
        }
    }
}

pub fn init() {
    let filter = EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_from_env("AIRHAND_LOG"))
        .unwrap_or_else(|_| "airhand=info,airhand_host=warn,airhand_player=warn".into());
    tracing_subscriber::registry()
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_ansi(false),
        )
        .with(Locations)
        .init();
}

pub struct Guard(Option<JoinHandle<()>>);

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(tx) = SINK.get() {
            let _ = tx.send(None);
        }
        if let Some(thread) = self.0.take() {
            let _ = thread.join();
        }
    }
}

pub fn start(dir: &Path) -> Option<Guard> {
    if std::env::var_os("AIRHAND_LOG_FILE").as_deref() != Some("1".as_ref()) {
        return None;
    }
    let dir = dir.to_owned();
    let (tx, rx) = sync_channel(128);
    let thread = std::thread::Builder::new()
        .name("airhand-log".into())
        .spawn(move || {
            if let Err(e) = collect(&dir, rx) {
                eprintln!("Airhand event log unavailable: {e}");
            }
        })
        .ok()?;
    SINK.set(tx).ok()?;
    Some(Guard(Some(thread)))
}

fn line(message: &str) -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("{seconds} {message}\n")
}

fn collect(dir: &Path, rx: Receiver<Message>) -> Result<()> {
    append(dir, &line(concat!("start ", env!("CARGO_PKG_VERSION"))))?;
    while let Ok(Some(first)) = rx.recv() {
        let mut batch = line(&first);
        let start = Instant::now();
        let mut stop = false;
        while let Some(wait) = Duration::from_secs(1).checked_sub(start.elapsed()) {
            match rx.recv_timeout(wait) {
                Ok(Some(message)) if batch.len() < 32 * 1024 => batch.push_str(&line(&message)),
                Ok(Some(_)) => (),
                Ok(None) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    stop = true;
                    break;
                }
                Err(_) => break,
            }
        }
        append(dir, &batch)?;
        if stop {
            break;
        }
    }
    append(dir, &line("stop"))
}

fn append(dir: &Path, batch: &str) -> Result<()> {
    let _guard = lock_directory(dir)?;
    let file = dir.join("desktop.log");
    let mut bytes =
        read_regular(&file, MAX_BYTES as u64)?.unwrap_or_else(|| HEADER.as_bytes().to_vec());
    ensure!(
        bytes.starts_with(HEADER.as_bytes()),
        "unrecognized log file"
    );
    if bytes.len() + batch.len() > MAX_BYTES {
        let mid = bytes.len() / 2;
        let next = bytes[mid..]
            .iter()
            .position(|c| *c == b'\n')
            .map_or(bytes.len(), |n| mid + n + 1);
        bytes.drain(HEADER.len()..next);
    }
    bytes.extend_from_slice(batch.as_bytes());
    write_atomic(&file, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_is_bounded_and_does_not_replace_foreign_files() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("logs");
        let file = dir.join("desktop.log");
        for _ in 0..12 {
            append(&dir, &"event\n".repeat(5000)).unwrap();
        }
        let bytes = std::fs::read(&file).unwrap();
        assert!(bytes.len() <= MAX_BYTES && bytes.starts_with(HEADER.as_bytes()));
        std::fs::write(&file, b"not ours").unwrap();
        assert!(append(&dir, "event\n").is_err());
        assert_eq!(std::fs::read(file).unwrap(), b"not ours");
    }
}
