//! Local terminal emulation shared by the native Airhand clients. Each tab owns
//! a screen, including its parser, history and modes, across session bindings.

pub mod frame;
pub mod input;
mod selection;

use std::sync::{Arc, Mutex};
use std::time::Instant;

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
pub use alacritty_terminal::grid::Scroll;
pub use alacritty_terminal::index::Side;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::{Config, Osc52, TermMode};
use alacritty_terminal::vte::ansi::{CursorStyle, Processor};
use serde::Deserialize;

#[derive(Clone, Copy)]
struct Size(usize, usize);

impl Size {
    fn new(cols: usize, rows: usize) -> Self {
        Self(cols.clamp(2, 500), rows.clamp(1, 300))
    }
}

impl Dimensions for Size {
    fn columns(&self) -> usize {
        self.0
    }
    fn screen_lines(&self) -> usize {
        self.1
    }
    fn total_lines(&self) -> usize {
        self.1
    }
}

#[derive(Default, Clone)]
struct Listener(Arc<Mutex<Vec<Event>>>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        if matches!(
            event,
            Event::Bell
                | Event::PtyWrite(_)
                | Event::ColorRequest(..)
                | Event::TextAreaSizeRequest(_)
        ) {
            self.0.lock().unwrap().push(event);
        }
    }
}

/// Named keys use the terminal clients' DOM-style names (for example,
/// `ArrowUp`); modifier bits are defined in [`input`].
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum Action {
    Resize { cols: usize, rows: usize },
    Key { name: String, mods: u8 },
    Text { text: String, mods: u8 },
    Paste { text: String, enter: bool },
    Scroll { lines: i32, x: usize, y: usize },
    Bottom,
    Copy,
}

/// Parser side effects. Replayed output must not send a second reply to the PTY.
pub struct Update {
    pub reply: String,
    pub bell: bool,
}

pub struct Screen {
    term: Term<Listener>,
    parser: Processor,
    listener: Listener,
}

impl Screen {
    fn config(size: Size) -> Config {
        Config {
            // Bound even wide (tablet) tabs by number of cells, not just lines.
            scrolling_history: (200_000 / size.columns()).min(4000),
            osc52: Osc52::Disabled,
            default_cursor_style: CursorStyle {
                blinking: true,
                ..Default::default()
            },
            ..Config::default()
        }
    }

    pub fn new(cols: usize, rows: usize) -> Self {
        let size = Size::new(cols, rows);
        let listener = Listener::default();
        Self {
            term: Term::new(Self::config(size), &size, listener.clone()),
            parser: Processor::new(),
            listener,
        }
    }

    fn flush_expired(&mut self) {
        if self
            .parser
            .sync_timeout()
            .sync_timeout()
            .is_some_and(|t| Instant::now() >= t)
        {
            self.parser.stop_sync(&mut self.term);
        }
    }

    /// Parse decoded output. The caller tracks wire bytes separately for ACKs.
    pub fn update(&mut self, data: &str) -> Update {
        self.flush_expired();
        self.parser.advance(&mut self.term, data.as_bytes());
        let mut reply = String::new();
        let mut bell = false;
        for event in self.listener.0.lock().unwrap().drain(..) {
            match event {
                Event::Bell => bell = true,
                Event::PtyWrite(s) => reply += &s,
                Event::ColorRequest(index, format) => reply += &format(self.rgb(index)),
                Event::TextAreaSizeRequest(format) => {
                    reply += &format(WindowSize {
                        num_cols: self.term.columns() as u16,
                        num_lines: self.term.screen_lines() as u16,
                        cell_width: 1,
                        cell_height: 1,
                    })
                }
                _ => (),
            }
        }
        Update { reply, bell }
    }

    pub fn alternate_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    /// History is local, even if a program has since enabled mouse reporting.
    pub fn mouse_reporting(&self) -> bool {
        self.term.grid().display_offset() == 0 && self.term.mode().intersects(TermMode::MOUSE_MODE)
    }

    /// Pointer coordinates are zero-based viewport cells, not pixels.
    pub fn mouse(&self, event: input::Mouse, x: usize, y: usize, mods: u8) -> Option<String> {
        // Shift+wheel may have scrolled into history during a remote drag.
        // The application still needs the release for the original press.
        if self.term.grid().display_offset() != 0 && !matches!(event, input::Mouse::Release(_)) {
            return None;
        }
        input::mouse(
            *self.term.mode(),
            event,
            x.min(self.term.columns() - 1),
            y.min(self.term.screen_lines() - 1),
            mods,
        )
    }

    /// Jump through history without sending any input, including in a TUI.
    pub fn scroll_history(&mut self, scroll: Scroll) {
        let scroll = match scroll {
            Scroll::Delta(lines) => Scroll::Delta(lines.clamp(-10000, 10000)),
            other => other,
        };
        self.term.scroll_display(scroll);
    }

    pub fn scroll(&mut self, lines: i32, x: usize, y: usize, mods: u8) -> String {
        if self.term.grid().display_offset() == 0
            && let Some(data) = input::wheel(
                *self.term.mode(),
                lines,
                x.min(self.term.columns() - 1),
                y.min(self.term.screen_lines() - 1),
                mods,
            )
        {
            return data;
        }
        self.scroll_history(Scroll::Delta(lines));
        String::new()
    }

    /// Encode input in the current terminal modes. Scrolling changes local
    /// history or returns remote input for a TUI; copying returns local text.
    pub fn action(&mut self, action: Action) -> String {
        let mode = *self.term.mode();
        let data = match action {
            Action::Resize { cols, rows } => {
                let size = Size::new(cols, rows);
                self.term.set_options(Self::config(size));
                self.term.resize(size);
                return String::new();
            }
            Action::Scroll { lines, x, y } => return self.scroll(lines, x, y, 0),
            Action::Bottom => String::new(),
            Action::Copy => {
                let first =
                    self.term.screen_lines() as i32 - self.term.total_lines().min(2000) as i32;
                return self
                    .term
                    .bounds_to_string(
                        Point::new(Line(first), Column(0)),
                        Point::new(self.term.bottommost_line(), self.term.last_column()),
                    )
                    .trim_end()
                    .to_owned();
            }
            Action::Key { name, mods } => {
                input::key(&name, mods, mode.contains(TermMode::APP_CURSOR))
            }
            Action::Text { text, mods } => input::text(&text, mods),
            Action::Paste { text, enter } => {
                input::paste(&text, enter, mode.contains(TermMode::BRACKETED_PASTE))
            }
        };
        if !data.is_empty() {
            self.clear_selection();
        }
        if self.term.grid().display_offset() != 0 {
            self.term.scroll_display(Scroll::Bottom);
        }
        data
    }
}
