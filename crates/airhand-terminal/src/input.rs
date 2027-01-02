use alacritty_terminal::term::TermMode;

// Same mask as the xterm modifier parameter minus one.
pub const SHIFT: u8 = 1;
pub const ALT: u8 = 2;
pub const CTRL: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left = 0,
    Middle = 1,
    Right = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mouse {
    Press(MouseButton),
    Release(MouseButton),
    Move(Option<MouseButton>),
}

pub(super) fn key(name: &str, mods: u8, app_cursor: bool) -> String {
    let p = 1 + (mods & 7);
    let alt = if mods & ALT != 0 { "\x1b" } else { "" };
    let ctrl = mods & CTRL != 0;
    let (code, ss3) = match name {
        "ArrowUp" => ("A", app_cursor),
        "ArrowDown" => ("B", app_cursor),
        "ArrowRight" => ("C", app_cursor),
        "ArrowLeft" => ("D", app_cursor),
        "Home" => ("H", app_cursor),
        "End" => ("F", app_cursor),
        "F1" => ("P", true),
        "F2" => ("Q", true),
        "F3" => ("R", true),
        "F4" => ("S", true),
        "Escape" => return format!("{alt}\x1b"),
        "Tab" if mods & SHIFT != 0 => return "\x1b[Z".into(),
        "Tab" => return format!("{alt}\t"),
        "Enter" => return format!("{alt}\r"),
        "Backspace" => return format!("{alt}{}", if ctrl { '\x08' } else { '\x7f' }),
        "Space" | " " => return format!("{alt}{}", if ctrl { '\0' } else { ' ' }),
        _ => {
            let n = match name {
                "Insert" => 2,
                "Delete" => 3,
                "PageUp" => 5,
                "PageDown" => 6,
                "F5" => 15,
                "F6" => 17,
                "F7" => 18,
                "F8" => 19,
                "F9" => 20,
                "F10" => 21,
                "F11" => 23,
                "F12" => 24,
                _ => return String::new(),
            };
            return if p > 1 {
                format!("\x1b[{n};{p}~")
            } else {
                format!("\x1b[{n}~")
            };
        }
    };
    if p > 1 {
        format!("\x1b[1;{p}{code}")
    } else if ss3 {
        format!("\x1bO{code}")
    } else {
        format!("\x1b[{code}")
    }
}

pub(super) fn text(text: &str, mods: u8) -> String {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if mods & (CTRL | ALT) == 0 {
        return text;
    }
    let mut out = String::new();
    for c in text.chars() {
        if mods & ALT != 0 {
            out.push('\x1b');
        }
        out.push(if mods & CTRL == 0 {
            c
        } else {
            match c {
                'a'..='z' | 'A'..='Z' => (c as u8 & 31) as char,
                '@' | ' ' | '2' => '\0',
                '[' | '3' => '\x1b',
                '\\' | '4' => '\x1c',
                ']' | '5' => '\x1d',
                '^' | '6' => '\x1e',
                '_' | '-' | '/' | '7' => '\x1f',
                '?' | '8' => '\x7f',
                _ => c,
            }
        });
    }
    out
}

pub(super) fn paste(s: &str, enter: bool, bracketed: bool) -> String {
    let mut out = text(s, 0);
    if bracketed {
        // A pasted escape must not terminate the bracket early.
        out.retain(|c| !matches!(c, '\x1b' | '\u{9b}'));
        out = format!("\x1b[200~{out}\x1b[201~");
    }
    if enter {
        out.push('\r');
    }
    out
}

fn report(mode: TermMode, button: u8, release: bool, x: usize, y: usize, mods: u8) -> String {
    let modifiers = (mods & (SHIFT | ALT | CTRL)) << 2;
    if mode.contains(TermMode::SGR_MOUSE) {
        let end = if release { 'm' } else { 'M' };
        return format!("\x1b[<{};{};{}{end}", button | modifiers, x + 1, y + 1);
    }
    // Without DECSET 1005, X10 coordinates are single bytes, and our wire
    // format is UTF-8. Never introduce extra bytes into a mouse report.
    let max = if mode.contains(TermMode::UTF8_MOUSE) {
        2014
    } else {
        94
    };
    let coord = |n: usize| char::from_u32(33 + n.min(max) as u32).unwrap();
    let code = (if release { 3 } else { button }) | modifiers;
    format!("\x1b[M{}{}{}", char::from(32 + code), coord(x), coord(y))
}

pub(super) fn mouse(mode: TermMode, event: Mouse, x: usize, y: usize, mods: u8) -> Option<String> {
    if !mode.intersects(TermMode::MOUSE_MODE) {
        return None;
    }
    let (button, release) = match event {
        Mouse::Press(button) => (button as u8, false),
        Mouse::Release(button) => (button as u8, true),
        Mouse::Move(button) if mode.contains(TermMode::MOUSE_MOTION) => {
            (32 + button.map_or(3, |b| b as u8), false)
        }
        Mouse::Move(Some(button)) if mode.contains(TermMode::MOUSE_DRAG) => {
            (32 + button as u8, false)
        }
        Mouse::Move(_) => return None,
    };
    Some(report(mode, button, release, x, y, mods))
}

pub(super) fn wheel(mode: TermMode, lines: i32, x: usize, y: usize, mods: u8) -> Option<String> {
    let up = lines > 0;
    let one = if mode.intersects(TermMode::MOUSE_MODE) {
        let button = if up { 64 } else { 65 };
        report(mode, button, false, x, y, mods)
    } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
        key(
            if up { "ArrowUp" } else { "ArrowDown" },
            0,
            mode.contains(TermMode::APP_CURSOR),
        )
    } else {
        return None;
    };
    Some(one.repeat(lines.unsigned_abs().min(64) as usize))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Screen;
    use MouseButton::{Left, Middle, Right};

    #[test]
    fn sgr_tracks_the_requested_events_coordinates_and_modifiers() {
        let mut screen = Screen::new(110, 40);
        screen.update("\x1b[?1006h");
        assert_eq!(screen.mouse(Mouse::Press(Left), 2, 3, 0), None);
        screen.update("\x1b[?1000h");
        assert_eq!(
            screen.mouse(Mouse::Press(Left), 2, 3, 0).as_deref(),
            Some("\x1b[<0;3;4M")
        );
        assert_eq!(
            screen.mouse(Mouse::Release(Left), 2, 3, 0).as_deref(),
            Some("\x1b[<0;3;4m")
        );
        assert_eq!(screen.mouse(Mouse::Move(Some(Left)), 2, 3, 0), None);
        screen.update("\x1b[?1002h");
        assert_eq!(screen.mouse(Mouse::Move(None), 2, 3, 0), None);
        assert_eq!(
            screen
                .mouse(Mouse::Move(Some(Right)), 500, 500, CTRL)
                .as_deref(),
            Some("\x1b[<50;110;40M")
        );
        screen.update("\x1b[?1003h");
        assert_eq!(
            screen.mouse(Mouse::Move(None), 2, 3, ALT).as_deref(),
            Some("\x1b[<43;3;4M")
        );
        assert_eq!(
            screen
                .mouse(Mouse::Press(Middle), 2, 3, ALT | CTRL)
                .as_deref(),
            Some("\x1b[<25;3;4M")
        );
        assert_eq!(screen.scroll(-2, 2, 3, CTRL), "\x1b[<81;3;4M".repeat(2));
        assert_eq!(screen.scroll(i32::MAX, 0, 0, 0), "\x1b[<64;1;1M".repeat(64));
        screen.update("\x1b[?1003l");
        assert!(!screen.mouse_reporting());
        assert_eq!(screen.mouse(Mouse::Release(Right), 0, 0, 0), None);
    }

    #[test]
    fn non_sgr_mouse_reports_and_alternate_scroll_are_mode_dependent() {
        let mut screen = Screen::new(150, 4);
        screen.update("\x1b[?1049h\x1b[?1h");
        assert_eq!(screen.scroll(-1, 0, 0, 0), "\x1bOB");
        screen.update("\x1b[?1007l");
        assert_eq!(screen.scroll(1, 0, 0, 0), "");
        screen.update("\x1b[?1002h");
        assert_eq!(
            screen.mouse(Mouse::Press(Right), 1, 2, 0).as_deref(),
            Some("\x1b[M\"\"#")
        );
        assert_eq!(
            screen.mouse(Mouse::Release(Right), 1, 2, 0).as_deref(),
            Some("\x1b[M#\"#")
        );
        assert_eq!(screen.scroll(1, 100, 1, 0), "\x1b[M`\x7f\"");
        screen.update("\x1b[?1005h");
        assert_eq!(screen.scroll(1, 100, 1, 0), "\x1b[M`\u{85}\"");
    }

    #[test]
    fn terminal_keys() {
        assert_eq!(key("ArrowUp", 0, false), "\x1b[A");
        assert_eq!(key("ArrowUp", 0, true), "\x1bOA");
        assert_eq!(key("ArrowRight", SHIFT | ALT, true), "\x1b[1;4C");
        assert_eq!(key("ArrowLeft", CTRL, false), "\x1b[1;5D");
        assert_eq!(key("End", 0, true), "\x1bOF");
        assert_eq!(key("PageUp", CTRL, false), "\x1b[5;5~");
        assert_eq!(key("F1", 0, false), "\x1bOP");
        assert_eq!(key("F4", SHIFT, false), "\x1b[1;2S");
        assert_eq!(key("F12", 0, false), "\x1b[24~");
        assert_eq!(key("Tab", SHIFT, false), "\x1b[Z");
        assert_eq!(key("Backspace", CTRL, false), "\x08");
        assert_eq!(key("Backspace", ALT, false), "\x1b\x7f");
        assert_eq!(key("Enter", ALT, false), "\x1b\r");
        assert_eq!(key("Nope", 0, false), "");
        assert_eq!(text("你好🙂\r\na\n", 0), "你好🙂\ra\r");
        assert_eq!(text("cC[ ?好", CTRL), "\x03\x03\x1b\0\x7f好");
        assert_eq!(text("x", CTRL | ALT), "\x1b\x18");
        assert_eq!(paste("a\nb", false, true), "\x1b[200~a\rb\x1b[201~");
        assert_eq!(paste("a", true, true), "\x1b[200~a\x1b[201~\r");
    }
}
