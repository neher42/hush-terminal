//! Mouse reporting: what a program that asked for the mouse (vim with
//! `mouse=a`, htop, tmux) receives when you click, drag or scroll.
//!
//! Programs turn it on with DECSET 1000 (clicks), 1002 (and drags) or 1003
//! (and any movement), and pick the encoding with 1006 (SGR) or 1005 (UTF-8).

use alacritty_terminal::term::TermMode;

use crate::keys::Mods;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
}

impl Button {
    pub fn from_gpui(button: gpui::MouseButton) -> Option<Self> {
        match button {
            gpui::MouseButton::Left => Some(Button::Left),
            gpui::MouseButton::Middle => Some(Button::Middle),
            gpui::MouseButton::Right => Some(Button::Right),
            gpui::MouseButton::Navigate(_) => None,
        }
    }

    fn code(self) -> u8 {
        match self {
            Button::Left => 0,
            Button::Middle => 1,
            Button::Right => 2,
            Button::WheelUp => 64,
            Button::WheelDown => 65,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    Press(Button),
    Release(Button),
    /// The mouse moved, with this button held, if any.
    Move(Option<Button>),
}

/// Whether the program wants to hear about `gesture`. While it does, clicks
/// and drags go to it instead of selecting text.
pub fn reports(mode: TermMode, gesture: Gesture) -> bool {
    match gesture {
        Gesture::Press(_) | Gesture::Release(_) => mode.intersects(TermMode::MOUSE_MODE),
        Gesture::Move(Some(_)) => mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION),
        Gesture::Move(None) => mode.contains(TermMode::MOUSE_MOTION),
    }
}

/// The cell under the mouse, counted from the top left of the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub column: usize,
    pub row: usize,
}

/// The bytes for a mouse event, or `None` when the program didn't ask for it
/// or its encoding can't express the cell.
pub fn encode(gesture: Gesture, mods: Mods, cell: Cell, mode: TermMode) -> Option<Vec<u8>> {
    if !reports(mode, gesture) {
        return None;
    }
    let sgr = mode.contains(TermMode::SGR_MOUSE);
    let mut code = match gesture {
        // Only SGR can tell which button went up.
        Gesture::Release(_) if !sgr => 3,
        Gesture::Press(button) | Gesture::Release(button) => button.code(),
        Gesture::Move(held) => 32 + held.map_or(3, Button::code),
    };
    code += 4 * u8::from(mods.shift) + 8 * u8::from(mods.alt) + 16 * u8::from(mods.ctrl);
    let (column, row) = (cell.column + 1, cell.row + 1);

    if sgr {
        let end = if matches!(gesture, Gesture::Release(_)) {
            'm'
        } else {
            'M'
        };
        return Some(format!("\x1b[<{code};{column};{row}{end}").into_bytes());
    }
    let utf8 = mode.contains(TermMode::UTF8_MOUSE);
    let mut bytes = b"\x1b[M".to_vec();
    for value in [usize::from(code), column, row] {
        push_coordinate(&mut bytes, 32 + value, utf8)?;
    }
    Some(bytes)
}

/// The default encoding fits values up to 255 in a byte; UTF-8 up to 2047.
fn push_coordinate(bytes: &mut Vec<u8>, value: usize, utf8: bool) -> Option<()> {
    if utf8 && value >= 128 {
        let ch = char::from_u32(u32::try_from(value).ok()?).filter(|_| value < 2048)?;
        let mut buffer = [0; 4];
        bytes.extend_from_slice(ch.encode_utf8(&mut buffer).as_bytes());
    } else {
        bytes.push(u8::try_from(value).ok()?);
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: Cell = Cell { column: 9, row: 4 };
    const NONE: Mods = Mods {
        ctrl: false,
        alt: false,
        shift: false,
    };

    fn sgr(mode: TermMode) -> TermMode {
        mode | TermMode::SGR_MOUSE
    }

    #[test]
    fn nothing_without_mouse_mode() {
        assert_eq!(
            encode(Gesture::Press(Button::Left), NONE, AT, TermMode::empty()),
            None
        );
        assert!(!reports(TermMode::SGR_MOUSE, Gesture::Press(Button::Left)));
    }

    #[test]
    fn sgr_clicks() {
        let mode = sgr(TermMode::MOUSE_REPORT_CLICK);
        assert_eq!(
            encode(Gesture::Press(Button::Left), NONE, AT, mode),
            Some(b"\x1b[<0;10;5M".to_vec())
        );
        assert_eq!(
            encode(Gesture::Release(Button::Right), NONE, AT, mode),
            Some(b"\x1b[<2;10;5m".to_vec())
        );
        let ctrl = Mods { ctrl: true, ..NONE };
        assert_eq!(
            encode(Gesture::Press(Button::Left), ctrl, AT, mode),
            Some(b"\x1b[<16;10;5M".to_vec())
        );
    }

    #[test]
    fn drags_and_motion_follow_the_mode() {
        let drag = Gesture::Move(Some(Button::Left));
        let hover = Gesture::Move(None);
        let clicks = sgr(TermMode::MOUSE_REPORT_CLICK);
        assert_eq!(encode(drag, NONE, AT, clicks), None);
        let drags = sgr(TermMode::MOUSE_DRAG);
        assert_eq!(
            encode(drag, NONE, AT, drags),
            Some(b"\x1b[<32;10;5M".to_vec())
        );
        assert_eq!(encode(hover, NONE, AT, drags), None);
        let motion = sgr(TermMode::MOUSE_MOTION);
        assert_eq!(
            encode(hover, NONE, AT, motion),
            Some(b"\x1b[<35;10;5M".to_vec())
        );
    }

    #[test]
    fn wheel() {
        let mode = sgr(TermMode::MOUSE_REPORT_CLICK);
        assert_eq!(
            encode(Gesture::Press(Button::WheelUp), NONE, AT, mode),
            Some(b"\x1b[<64;10;5M".to_vec())
        );
        assert_eq!(
            encode(Gesture::Press(Button::WheelDown), NONE, AT, mode),
            Some(b"\x1b[<65;10;5M".to_vec())
        );
    }

    #[test]
    fn default_encoding() {
        let mode = TermMode::MOUSE_REPORT_CLICK;
        assert_eq!(
            encode(Gesture::Press(Button::Left), NONE, AT, mode),
            Some(vec![0x1b, b'[', b'M', 32, 32 + 10, 32 + 5])
        );
        // Releases don't say which button.
        assert_eq!(
            encode(Gesture::Release(Button::Right), NONE, AT, mode),
            Some(vec![0x1b, b'[', b'M', 32 + 3, 32 + 10, 32 + 5])
        );
        let far = Cell {
            column: 300,
            row: 0,
        };
        assert_eq!(encode(Gesture::Press(Button::Left), NONE, far, mode), None);
    }

    #[test]
    fn utf8_encoding_reaches_further() {
        let mode = TermMode::MOUSE_REPORT_CLICK | TermMode::UTF8_MOUSE;
        let far = Cell {
            column: 299,
            row: 0,
        };
        let mut expected = vec![0x1b, b'[', b'M', 32];
        expected.extend_from_slice("\u{14c}".as_bytes()); // 32 + 300
        expected.push(32 + 1);
        assert_eq!(
            encode(Gesture::Press(Button::Left), NONE, far, mode),
            Some(expected)
        );
    }
}
