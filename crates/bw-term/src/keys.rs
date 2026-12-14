//! Keys and pasted text as the bytes a terminal program expects.

/// Keys that a program can receive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    /// `F1` to `F12`.
    F(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

impl Modifiers {
    /// The number xterm puts in modified key sequences; 1 means none.
    const fn code(self) -> u8 {
        1 + self.shift as u8 + 2 * self.alt as u8 + 4 * self.ctrl as u8
    }
}

/// Bytes of a key, or `None` when a terminal has no code for it.
/// `app_cursor` is the mode in which programs expect other arrow codes.
#[must_use]
pub fn encode_key(key: Key, mods: Modifiers, app_cursor: bool) -> Option<Vec<u8>> {
    let plain = |bytes: &[u8]| {
        let mut out = Vec::with_capacity(bytes.len() + 1);
        if mods.alt {
            out.push(0x1b);
        }
        out.extend_from_slice(bytes);
        out
    };
    // `ESC [ A`, or `ESC [ 1 ; 5 A` with modifiers.
    let letter = |c: char| {
        match mods.code() {
            1 if app_cursor => format!("\x1bO{c}"),
            1 => format!("\x1b[{c}"),
            m => format!("\x1b[1;{m}{c}"),
        }
        .into_bytes()
    };
    let number = |n: u8| {
        match mods.code() {
            1 => format!("\x1b[{n}~"),
            m => format!("\x1b[{n};{m}~"),
        }
        .into_bytes()
    };
    Some(match key {
        Key::Char(c) if mods.ctrl => plain(&[control_code(c)?]),
        Key::Char(c) if c.is_control() => return None,
        Key::Char(c) => plain(c.encode_utf8(&mut [0; 4]).as_bytes()),
        Key::Enter => plain(b"\r"),
        Key::Tab if mods.shift => b"\x1b[Z".to_vec(),
        Key::Tab => plain(b"\t"),
        Key::Backspace if mods.ctrl => plain(b"\x08"),
        Key::Backspace => plain(b"\x7f"),
        Key::Escape => plain(b"\x1b"),
        Key::Up => letter('A'),
        Key::Down => letter('B'),
        Key::Right => letter('C'),
        Key::Left => letter('D'),
        Key::Home => letter('H'),
        Key::End => letter('F'),
        Key::Insert => number(2),
        Key::Delete => number(3),
        Key::PageUp => number(5),
        Key::PageDown => number(6),
        Key::F(n @ 1..=4) => {
            let c = char::from(b'P' + (n - 1));
            match mods.code() {
                1 => format!("\x1bO{c}"),
                m => format!("\x1b[1;{m}{c}"),
            }
            .into_bytes()
        }
        Key::F(5) => number(15),
        Key::F(n @ 6..=10) => number(n + 11),
        Key::F(n @ 11..=12) => number(n + 12),
        Key::F(_) => return None,
    })
}

/// `Ctrl` with a character: only letters and a few signs have a code.
const fn control_code(c: char) -> Option<u8> {
    Some(match c {
        'a'..='z' | 'A'..='Z' => (c as u8) & 0x1f,
        ' ' | '@' | '2' => 0,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '/' | '7' => 0x1f,
        '?' | '8' => 0x7f,
        _ => return None,
    })
}

/// Removes control characters, so that text can never act as a key. Line
/// ends become `\n`; tabs stay.
#[must_use]
pub fn clean_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .chars()
        .map(|c| if c == '\r' { '\n' } else { c })
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

/// Bytes of pasted text. Programs that understand bracketed paste receive it
/// as one block; others receive the lines as if they were typed.
#[must_use]
pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    let text = clean_text(text);
    if bracketed { format!("\x1b[200~{text}\x1b[201~").into_bytes() } else { text.replace('\n', "\r").into_bytes() }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Modifiers = Modifiers { shift: false, alt: false, ctrl: false };
    const CTRL: Modifiers = Modifiers { ctrl: true, ..NONE };
    const ALT: Modifiers = Modifiers { alt: true, ..NONE };
    const SHIFT: Modifiers = Modifiers { shift: true, ..NONE };

    fn key(key: Key, mods: Modifiers) -> String {
        String::from_utf8(encode_key(key, mods, false).unwrap()).unwrap()
    }

    #[test]
    fn keys_have_the_usual_codes() {
        assert_eq!(key(Key::Char('ç'), NONE), "ç");
        assert_eq!(key(Key::Char('c'), CTRL), "\x03");
        assert_eq!(key(Key::Char('C'), CTRL), "\x03");
        assert_eq!(key(Key::Char('b'), ALT), "\x1bb");
        assert_eq!(key(Key::Enter, NONE), "\r");
        assert_eq!(key(Key::Escape, NONE), "\x1b");
        assert_eq!(key(Key::Tab, NONE), "\t");
        assert_eq!(key(Key::Tab, SHIFT), "\x1b[Z");
        assert_eq!(key(Key::Up, NONE), "\x1b[A");
        assert_eq!(key(Key::Left, CTRL), "\x1b[1;5D");
        assert_eq!(key(Key::Delete, NONE), "\x1b[3~");
        assert_eq!(key(Key::F(1), NONE), "\x1bOP");
        assert_eq!(key(Key::F(5), NONE), "\x1b[15~");
        assert_eq!(key(Key::F(6), NONE), "\x1b[17~");
        assert_eq!(key(Key::F(11), NONE), "\x1b[23~");
        assert_eq!(encode_key(Key::Up, NONE, true), Some(b"\x1bOA".to_vec()));
        assert_eq!(encode_key(Key::Char('é'), CTRL, false), None);
        assert_eq!(encode_key(Key::Char('\x1b'), NONE, false), None);
        assert_eq!(encode_key(Key::F(13), NONE, false), None);
    }

    #[test]
    fn pasted_text_cannot_act_as_keys() {
        let nasty = "a\x1b[201~b\x03\u{9b}c\r\nd\te\rf\0";
        assert_eq!(clean_text(nasty), "a[201~bc\nd\te\nf");
        assert_eq!(encode_paste(nasty, true), b"\x1b[200~a[201~bc\nd\te\nf\x1b[201~");
        assert_eq!(encode_paste("a\nb", false), b"a\rb");
    }
}
