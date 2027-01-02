//! Native screen handles and the JNI / C ABI display list. Parse on the
//! session poller; only the visible view pulls frames.

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use airhand_terminal::{Action, frame::CursorShape};
use serde_json::json;

pub(crate) struct Screen(airhand_terminal::Screen);

type Shared = Arc<Mutex<Screen>>;
static SCREENS: LazyLock<Mutex<HashMap<i64, Shared>>> = LazyLock::new(Mutex::default);
static NEXT: AtomicI64 = AtomicI64::new(1);

pub fn create(cols: usize, rows: usize) -> i64 {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let screen = Screen::new(cols, rows);
    SCREENS
        .lock()
        .unwrap()
        .insert(id, Arc::new(Mutex::new(screen)));
    id
}

pub fn release(id: i64) {
    let screen = SCREENS.lock().unwrap().remove(&id);
    drop(screen);
}

pub(crate) fn lookup(id: i64) -> Option<Shared> {
    SCREENS.lock().unwrap().get(&id).cloned()
}

/// Low-frequency UI actions. JSON also carries control characters (including NUL)
/// unambiguously through both JNI and the C string ABI.
pub fn action(id: i64, json: &str) -> Option<String> {
    let screen = lookup(id)?;
    let action = serde_json::from_str(json).ok()?;
    let data = screen.lock().unwrap().action(action);
    Some(json!({ "data": data }).to_string())
}

pub fn frame(id: i64, full: bool) -> Option<Vec<u8>> {
    let screen = lookup(id)?;
    // Never wait for a burst of output on the display thread. Retry at next vsync.
    let mut screen = screen.try_lock().ok()?;
    Some(screen.frame(full))
}

fn put(out: &mut Vec<u8>, value: usize) {
    out.extend_from_slice(&(value as u16).to_le_bytes());
}

impl Screen {
    fn new(cols: usize, rows: usize) -> Self {
        Self(airhand_terminal::Screen::new(cols, rows))
    }

    fn action(&mut self, action: Action) -> String {
        self.0.action(action)
    }

    #[cfg(test)]
    fn feed(&mut self, term: u32, data: &str, bytes: u32) -> Vec<u8> {
        self.feed_output(term, data, bytes, false)
    }

    pub(crate) fn feed_output(
        &mut self,
        term: u32,
        data: &str,
        bytes: u32,
        historical: bool,
    ) -> Vec<u8> {
        let mut update = self.0.update(data);
        if historical {
            update.reply.clear();
            update.bell = false;
        }
        json!({"type":"terminalUpdate", "term":term, "bytes":bytes,
               "reply":update.reply, "bell":update.bell})
        .to_string()
        .into_bytes()
    }

    /// Incremental binary display list, little endian. Header (all u16): columns,
    /// rows, cursor column/row, flags, scroll offset, history length. Then until EOF:
    /// row number, run count, [column, width, fg (u32), bg (u32), style, byte count,
    /// UTF-8]. A row replaces the entire cached row, including when empty.
    fn frame(&mut self, full: bool) -> Vec<u8> {
        let frame = self.0.display(full);
        let mut out = Vec::with_capacity(if full { frame.rows * 80 } else { 256 });
        let shape = match frame.cursor {
            CursorShape::Hidden => 0,
            CursorShape::Underline => 2,
            CursorShape::Beam => 3,
            _ => 1,
        };
        let flags = shape
            | usize::from(frame.blinking) << 2
            | usize::from(frame.alternate_or_mouse) << 3
            | usize::from(frame.syncing) << 4;
        for n in [
            frame.cols,
            frame.rows,
            frame.cursor_x,
            frame.cursor_y,
            flags,
            frame.offset,
            frame.history,
        ] {
            put(&mut out, n);
        }
        for &y in &frame.lines {
            put(&mut out, y);
            let count_at = out.len();
            put(&mut out, 0);
            let mut count = 0u16;
            frame.runs(y, |run| {
                put(&mut out, run.column);
                put(&mut out, run.width);
                out.extend_from_slice(&(0xff000000 | run.fg).to_le_bytes());
                out.extend_from_slice(&(0xff000000 | run.bg).to_le_bytes());
                let style = usize::from(run.bold)
                    | usize::from(run.italic) << 1
                    | usize::from(run.underline) << 2
                    | usize::from(run.strikeout) << 3;
                put(&mut out, style);
                put(&mut out, run.text.len());
                out.extend_from_slice(run.text.as_bytes());
                count += 1;
            });
            out[count_at..count_at + 2].copy_from_slice(&count.to_le_bytes());
        }
        out
    }
}
