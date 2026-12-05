//! Translates key presses into the bytes a terminal program expects.
//!
//! Plain typed text isn't handled here: it goes through macOS's text input
//! (see `input.rs`), so dead keys, Option characters and input methods work.

#[derive(Debug, Clone, Copy, Default)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl Mods {
    /// xterm's modifier parameter: 1 plus shift 1, alt 2, ctrl 4.
    fn param(self) -> u8 {
        1 + u8::from(self.shift) + 2 * u8::from(self.alt) + 4 * u8::from(self.ctrl)
    }
}

/// Bytes for a key press, or `None` for typed text (left to the text input
/// system) and keys the terminal ignores.
///
/// `app_cursor` is the DECCKM mode some programs (vim, less) switch on.
/// `option_as_meta` makes Option send Esc before the key, as Meta, instead of
/// typing the character macOS puts on Option (like `@` or `{` on many layouts).
pub fn to_bytes(
    key: &str,
    key_char: Option<&str>,
    mods: Mods,
    app_cursor: bool,
    option_as_meta: bool,
) -> Option<Vec<u8>> {
    if let Some(bytes) = named(key, mods, app_cursor, option_as_meta) {
        return Some(bytes);
    }
    // Esc before the key: Meta, or Option on a key Ctrl already turned into a code.
    let esc = |mut bytes: Vec<u8>, prefix: bool| {
        if prefix {
            bytes.insert(0, 0x1b);
        }
        bytes
    };

    if mods.ctrl {
        return control(key).map(|byte| esc(vec![byte], mods.alt));
    }

    if mods.alt && option_as_meta {
        let text = if key == "space" {
            " ".to_owned()
        } else if key.chars().count() == 1 {
            // GPUI keeps shift for letters and reports the shifted symbol otherwise.
            if mods.shift {
                key.to_uppercase()
            } else {
                key.to_owned()
            }
        } else {
            key_char?.to_owned()
        };
        return Some(esc(text.into_bytes(), true));
    }

    None
}

fn named(key: &str, mods: Mods, app_cursor: bool, option_as_meta: bool) -> Option<Vec<u8>> {
    let m = mods.param();
    let csi = |code: &str| format!("\x1b[{code}").into_bytes();
    // Arrows, Home and End: ESC O x in cursor key mode, ESC [ 1;m x with modifiers.
    let cursor_key = |code: char| {
        Some(if m > 1 {
            csi(&format!("1;{m}{code}"))
        } else if app_cursor {
            format!("\x1bO{code}").into_bytes()
        } else {
            csi(&code.to_string())
        })
    };
    // Page Up, Delete and friends: ESC [ n ~, or ESC [ n;m ~ with modifiers.
    let tilde = |n: u8| {
        Some(if m > 1 {
            csi(&format!("{n};{m}~"))
        } else {
            csi(&format!("{n}~"))
        })
    };
    // F1–F4: ESC O P–S, or ESC [ 1;m P–S with modifiers.
    let ss3 = |code: char| {
        Some(if m > 1 {
            csi(&format!("1;{m}{code}"))
        } else {
            format!("\x1bO{code}").into_bytes()
        })
    };
    // Option alone on ←/→ moves by word in shells, as in Terminal and Ghostty.
    let word = mods.alt && !mods.ctrl && !mods.shift;
    let meta = mods.alt && option_as_meta;

    match key {
        "enter" => Some(if meta {
            b"\x1b\r".to_vec()
        } else {
            b"\r".to_vec()
        }),
        "backspace" => Some(match (mods.ctrl, mods.alt) {
            (_, true) => b"\x1b\x7f".to_vec(),
            (true, false) => vec![0x08],
            _ => vec![0x7f],
        }),
        "tab" => Some(if mods.shift {
            csi("Z")
        } else if meta {
            b"\x1b\t".to_vec()
        } else {
            b"\t".to_vec()
        }),
        "escape" => Some(if meta {
            b"\x1b\x1b".to_vec()
        } else {
            b"\x1b".to_vec()
        }),
        "left" if word => Some(b"\x1bb".to_vec()),
        "right" if word => Some(b"\x1bf".to_vec()),
        "up" => cursor_key('A'),
        "down" => cursor_key('B'),
        "right" => cursor_key('C'),
        "left" => cursor_key('D'),
        "home" => cursor_key('H'),
        "end" => cursor_key('F'),
        "insert" => tilde(2),
        "delete" => tilde(3),
        "pageup" => tilde(5),
        "pagedown" => tilde(6),
        "f1" => ss3('P'),
        "f2" => ss3('Q'),
        "f3" => ss3('R'),
        "f4" => ss3('S'),
        "f5" => tilde(15),
        "f6" => tilde(17),
        "f7" => tilde(18),
        "f8" => tilde(19),
        "f9" => tilde(20),
        "f10" => tilde(21),
        "f11" => tilde(23),
        "f12" => tilde(24),
        "f13" => tilde(25),
        "f14" => tilde(26),
        "f15" => tilde(28),
        "f16" => tilde(29),
        "f17" => tilde(31),
        "f18" => tilde(32),
        "f19" => tilde(33),
        "f20" => tilde(34),
        _ => None,
    }
}

/// The control code for Ctrl and a key, as in xterm.
fn control(key: &str) -> Option<u8> {
    let mut chars = key.chars();
    let c = chars.next()?;
    if chars.next().is_none() && c.is_ascii_alphabetic() {
        return Some((c.to_ascii_lowercase() as u8) - b'a' + 1);
    }
    match key {
        "space" | "@" | "2" => Some(0),
        "[" | "3" => Some(0x1b),
        "\\" | "4" => Some(0x1c),
        "]" | "5" => Some(0x1d),
        "^" | "6" => Some(0x1e),
        "_" | "-" | "/" | "7" => Some(0x1f),
        "?" | "8" => Some(0x7f),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Mods = Mods {
        ctrl: false,
        alt: false,
        shift: false,
    };
    const SHIFT: Mods = Mods {
        shift: true,
        ..NONE
    };
    const ALT: Mods = Mods { alt: true, ..NONE };
    const CTRL: Mods = Mods { ctrl: true, ..NONE };

    fn bytes(key: &str, key_char: Option<&str>, mods: Mods) -> Option<Vec<u8>> {
        to_bytes(key, key_char, mods, false, false)
    }

    #[test]
    fn typed_text_goes_to_the_text_input_system() {
        assert_eq!(bytes("a", Some("a"), NONE), None);
        assert_eq!(bytes("a", Some("A"), SHIFT), None);
        assert_eq!(bytes("space", Some(" "), NONE), None);
        assert_eq!(bytes("enter", None, NONE), Some(b"\r".to_vec()));
        assert_eq!(bytes("backspace", None, NONE), Some(b"\x7f".to_vec()));
    }

    #[test]
    fn control_keys() {
        assert_eq!(bytes("c", None, CTRL), Some(vec![3]));
        assert_eq!(bytes("r", None, CTRL), Some(vec![18]));
        assert_eq!(bytes("space", None, CTRL), Some(vec![0]));
        assert_eq!(bytes("/", None, CTRL), Some(vec![0x1f]));
        assert_eq!(bytes("6", None, CTRL), Some(vec![0x1e]));
        let ctrl_alt = Mods { alt: true, ..CTRL };
        assert_eq!(bytes("b", None, ctrl_alt), Some(b"\x1b\x02".to_vec()));
    }

    #[test]
    fn arrows_follow_cursor_key_mode() {
        assert_eq!(bytes("up", None, NONE), Some(b"\x1b[A".to_vec()));
        assert_eq!(
            to_bytes("up", None, NONE, true, false),
            Some(b"\x1bOA".to_vec())
        );
    }

    #[test]
    fn modifiers_reach_special_keys() {
        assert_eq!(bytes("right", None, SHIFT), Some(b"\x1b[1;2C".to_vec()));
        assert_eq!(bytes("left", None, CTRL), Some(b"\x1b[1;5D".to_vec()));
        assert_eq!(bytes("home", None, SHIFT), Some(b"\x1b[1;2H".to_vec()));
        assert_eq!(bytes("delete", None, CTRL), Some(b"\x1b[3;5~".to_vec()));
        // Modifiers win over cursor key mode.
        assert_eq!(
            to_bytes("up", None, CTRL, true, false),
            Some(b"\x1b[1;5A".to_vec())
        );
        let ctrl_shift = Mods {
            shift: true,
            ..CTRL
        };
        assert_eq!(bytes("up", None, ctrl_shift), Some(b"\x1b[1;6A".to_vec()));
    }

    #[test]
    fn option_arrows_move_by_word() {
        assert_eq!(bytes("left", None, ALT), Some(b"\x1bb".to_vec()));
        assert_eq!(bytes("right", None, ALT), Some(b"\x1bf".to_vec()));
        assert_eq!(bytes("up", None, ALT), Some(b"\x1b[1;3A".to_vec()));
        let alt_shift = Mods { shift: true, ..ALT };
        assert_eq!(bytes("left", None, alt_shift), Some(b"\x1b[1;4D".to_vec()));
    }

    #[test]
    fn function_keys_and_insert() {
        assert_eq!(bytes("f1", None, NONE), Some(b"\x1bOP".to_vec()));
        assert_eq!(bytes("f1", None, SHIFT), Some(b"\x1b[1;2P".to_vec()));
        assert_eq!(bytes("f5", None, NONE), Some(b"\x1b[15~".to_vec()));
        assert_eq!(bytes("f12", None, CTRL), Some(b"\x1b[24;5~".to_vec()));
        assert_eq!(bytes("insert", None, NONE), Some(b"\x1b[2~".to_vec()));
        assert_eq!(bytes("pageup", None, NONE), Some(b"\x1b[5~".to_vec()));
    }

    #[test]
    fn option_types_its_character_unless_it_is_meta() {
        // Option-L is @ on German keyboards; it's typed, not sent as Esc l.
        assert_eq!(bytes("l", Some("@"), ALT), None);
        assert_eq!(
            to_bytes("l", Some("@"), ALT, false, true),
            Some(b"\x1bl".to_vec())
        );
        let alt_shift = Mods { shift: true, ..ALT };
        assert_eq!(
            to_bytes("b", Some("ı"), alt_shift, false, true),
            Some(b"\x1bB".to_vec())
        );
        assert_eq!(
            to_bytes(".", Some("…"), ALT, false, true),
            Some(b"\x1b.".to_vec())
        );
        // Option-Backspace deletes a word either way.
        assert_eq!(bytes("backspace", None, ALT), Some(b"\x1b\x7f".to_vec()));
    }
}
