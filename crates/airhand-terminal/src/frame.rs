//! A frame borrows the grid. A damaged row replaces the entire cached row,
//! including when empty. ASCII with matching attributes is sent in one run.
//! Fallback fonts, combining marks and wide characters get explicit cell
//! positions (no cumulative drift).

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::selection::SelectionRange;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{TermDamage, TermMode};
pub use alacritty_terminal::vte::ansi::CursorShape;
use alacritty_terminal::vte::ansi::{Color, Rgb};

use super::Screen;

const FG: u32 = 0xe3e6ef;
pub const BG: u32 = 0x0b0d14;
const ANSI: [u32; 16] = [
    0x1b1e28, 0xff5d6c, 0x35d49a, 0xf5b84a, 0x7c95ff, 0xc792ea, 0x5ccfe6, 0xd5d8e2, 0x5c6370,
    0xff7a86, 0x5ee3b0, 0xffcc6b, 0x9aaeff, 0xdcb0f5, 0x86e1f0, 0xffffff,
];

pub struct Frame<'a> {
    screen: &'a Screen,
    selection: Option<SelectionRange>,
    pub cols: usize,
    pub rows: usize,
    pub cursor_x: usize,
    pub cursor_y: usize,
    pub cursor: CursorShape,
    pub blinking: bool,
    pub alternate_or_mouse: bool,
    pub syncing: bool,
    pub offset: usize,
    pub history: usize,
    pub lines: Vec<usize>,
}

/// Colors are packed RGB. Width is in cells, independent of the UTF-8 length.
pub struct Run<'a> {
    pub column: usize,
    pub width: usize,
    pub fg: u32,
    pub bg: u32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
    pub text: &'a str,
}

fn ascii(cell: &Cell) -> bool {
    cell.c.is_ascii()
        && cell.zerowidth().is_none()
        && !cell.flags.intersects(
            Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER,
        )
}

impl Screen {
    pub(super) fn rgb(&self, index: usize) -> Rgb {
        if let Some(rgb) = self.term.colors()[index] {
            return rgb;
        }
        let v = match index {
            0..=15 => ANSI[index],
            16..=231 => {
                let n = index - 16;
                let channel = |i: usize| [0, 95, 135, 175, 215, 255][i % 6];
                channel(n / 36) << 16 | channel(n / 6) << 8 | channel(n)
            }
            232..=255 => (8 + (index as u32 - 232) * 10) * 0x010101,
            257 => BG,
            258 => 0xaab8ff,
            259..=266 => ANSI[index - 259],
            _ => FG,
        };
        Rgb {
            r: (v >> 16) as u8,
            g: (v >> 8) as u8,
            b: v as u8,
        }
    }

    fn color(&self, color: Color, dim: bool) -> u32 {
        let rgb = match color {
            Color::Named(index) => self.rgb(index as usize),
            Color::Indexed(index) => self.rgb(index as usize),
            Color::Spec(rgb) => rgb,
        };
        let channel = |v: u8| if dim { (v as u32 * 2 / 3) as u8 } else { v };
        u32::from_be_bytes([0, channel(rgb.r), channel(rgb.g), channel(rgb.b)])
    }

    /// Consume damage, or visit every visible row for an uncached renderer.
    pub fn display(&mut self, full: bool) -> Frame<'_> {
        self.flush_expired();
        let rows = self.term.screen_lines();
        let cursor = self.term.grid().cursor.point;
        let style = self.term.cursor_style();
        let offset = self.term.grid().display_offset();
        let mode = *self.term.mode();
        let lines = match self.term.damage() {
            TermDamage::Partial(lines) if !full => lines.map(|l| l.line).collect(),
            _ => (0..rows).collect(),
        };
        self.term.reset_damage();
        Frame {
            screen: self,
            selection: self.selection_range(),
            cols: self.term.columns(),
            rows,
            cursor_x: cursor.column.0,
            cursor_y: cursor.line.0 as usize,
            cursor: if mode.contains(TermMode::SHOW_CURSOR) && offset == 0 {
                style.shape
            } else {
                CursorShape::Hidden
            },
            blinking: style.blinking,
            alternate_or_mouse: mode.intersects(TermMode::ALT_SCREEN | TermMode::MOUSE_MODE),
            syncing: self.parser.sync_timeout().sync_timeout().is_some(),
            offset,
            history: self.term.history_size(),
            lines,
        }
    }
}

impl Frame<'_> {
    /// Selected columns on one visible row, with an exclusive right edge.
    pub fn selection(&self, y: usize) -> Option<std::ops::Range<usize>> {
        let range = self.selection?;
        if y >= self.rows {
            return None;
        }
        let line = Line(y as i32 - self.offset as i32);
        if line < range.start.line || line > range.end.line {
            return None;
        }
        let start = if line == range.start.line {
            range.start.column.0
        } else {
            0
        };
        let end = if line == range.end.line {
            range.end.column.0 + 1
        } else {
            self.cols
        };
        Some(start..end)
    }

    /// Visit one visible line, reusing the text buffer between runs.
    pub fn runs(&self, y: usize, mut emit: impl FnMut(Run<'_>)) {
        let row = &self.screen.term.grid()[Line(y as i32 - self.offset as i32)];
        let mut text = String::new();
        let mut x = 0;
        while x < self.cols {
            let cell = &row[Column(x)];
            let f = cell.flags;
            let start = x;
            x += 1;
            if f.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let mut fg = self.screen.color(cell.fg, f.contains(Flags::DIM));
            let mut bg = self.screen.color(cell.bg, false);
            if f.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            let underline = f.intersects(Flags::ALL_UNDERLINES);
            let strikeout = f.contains(Flags::STRIKEOUT);
            let plain = ascii(cell);
            if plain {
                while x < self.cols {
                    let c = &row[Column(x)];
                    if c.fg != cell.fg || c.bg != cell.bg || c.flags != f || !ascii(c) {
                        break;
                    }
                    x += 1;
                }
            }
            let mut end = x;
            if plain && !underline && !strikeout && bg == BG {
                while end > start && row[Column(end - 1)].c == ' ' {
                    end -= 1;
                }
                if start == end {
                    continue;
                }
            }
            text.clear();
            if !f.contains(Flags::HIDDEN) {
                if plain {
                    text.reserve(end - start);
                    for i in start..end {
                        let c = row[Column(i)].c;
                        text.push(if c.is_ascii_control() { ' ' } else { c });
                    }
                } else {
                    text.push(cell.c);
                    text.extend(cell.zerowidth().unwrap_or_default().iter().take(32));
                }
            }
            emit(Run {
                column: start,
                width: end - start + usize::from(f.contains(Flags::WIDE_CHAR)),
                fg,
                bg,
                bold: f.contains(Flags::BOLD),
                italic: f.contains(Flags::ITALIC),
                underline,
                strikeout,
                text: &text,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_runs_keep_cell_positions_and_hide_concealed_text() {
        let mut screen = Screen::new(30, 3);
        let update = screen.update("\x1b[1;3;4;9;31mABC\x1b[0m中e\u{301}\x1b[8msecret\x07\x1b[6n");
        assert!(update.bell);
        assert_eq!(update.reply, "\x1b[1;13R");
        let frame = screen.display(true);
        assert_eq!(frame.lines, [0, 1, 2]);
        let mut runs = vec![];
        frame.runs(0, |run| {
            if run.column == 0 {
                assert!(run.bold && run.italic && run.underline && run.strikeout);
                assert_eq!((run.fg, run.bg), (ANSI[1], BG));
            }
            runs.push((run.column, run.width, run.text.to_owned()));
        });
        assert_eq!(
            runs,
            [
                (0, 3, "ABC".into()),
                (3, 2, "中".into()),
                (5, 1, "e\u{301}".into()),
                (6, 6, "".into()),
            ]
        );
    }
}
