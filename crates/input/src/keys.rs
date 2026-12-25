//! Key combinations and typed text, for one app.

use std::thread::sleep;
use std::time::Duration;

use objc2_core_graphics::{CGEvent, CGEventFlags};

/// The gap between events. Without it, some apps drop or reorder them.
const GAP: Duration = Duration::from_millis(4);
/// The most UTF-16 units one keyboard event carries.
const CHUNK: usize = 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub command: bool,
    pub shift: bool,
    pub option: bool,
    pub control: bool,
    pub function: bool,
}

impl Modifiers {
    fn hold(&mut self, name: &str) -> bool {
        let modifier = match name {
            "cmd" | "command" | "super" | "meta" | "win" => &mut self.command,
            "shift" => &mut self.shift,
            "alt" | "option" | "opt" => &mut self.option,
            "ctrl" | "control" => &mut self.control,
            "fn" | "function" => &mut self.function,
            _ => return false,
        };
        *modifier = true;
        true
    }

    /// Reads modifiers alone, such as `ctrl+shift`.
    fn parse(text: &str) -> Result<Self, String> {
        let mut modifiers = Self::default();
        for name in text.split('+').map(str::trim) {
            if !modifiers.hold(&name.to_lowercase()) {
                return Err(format!("Unknown modifier key {name:?}"));
            }
        }
        Ok(modifiers)
    }

    fn flags(self) -> CGEventFlags {
        let mut flags = CGEventFlags::empty();
        flags.set(CGEventFlags::MaskCommand, self.command);
        flags.set(CGEventFlags::MaskShift, self.shift);
        flags.set(CGEventFlags::MaskAlternate, self.option);
        flags.set(CGEventFlags::MaskControl, self.control);
        flags.set(CGEventFlags::MaskSecondaryFn, self.function);
        flags
    }
}

/// A key with the modifiers held down, such as `cmd+shift+n`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Combo {
    pub modifiers: Modifiers,
    code: u16,
    /// Whether the key alone writes a character.
    prints: bool,
}

impl Combo {
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        // In `cmd++` and `+`, the last plus sign is the key.
        let (held, key) = match text.strip_suffix('+') {
            Some(held) => (held.strip_suffix('+').unwrap_or(held), "+"),
            None => text.rsplit_once('+').unwrap_or(("", text)),
        };
        let mut modifiers = match held {
            "" => Modifiers::default(),
            held => Modifiers::parse(held)?,
        };
        let key = key.trim();
        if let Some(code) = named(&key.to_lowercase()) {
            return Ok(Self {
                modifiers,
                code,
                prints: code == 49,
            });
        }
        let mut letters = key.chars();
        if let (Some(letter), None) = (letters.next(), letters.next())
            && let Some((code, shifted)) = printed(letter)
        {
            modifiers.shift |= shifted && !(letter.is_ascii_uppercase() && modifiers.command);
            return Ok(Self {
                modifiers,
                code,
                prints: true,
            });
        }
        Err(format!(
            "Unknown key {key:?}. Use names such as Return, Tab, Escape, Delete, Up or F5, a single \
             character, and + between keys, as in cmd+shift+n."
        ))
    }

    /// Whether pressing it writes a character instead of running a shortcut.
    pub fn types_a_character(&self) -> bool {
        self.prints && !self.modifiers.command && !self.modifiers.control
    }

    /// Whether it presses the default or the focused button: Return, Enter or Space.
    pub fn presses_a_button(&self) -> bool {
        matches!(self.code, 36 | 49 | 76)
    }

    /// Presses it in the app `pid`.
    pub fn press(&self, pid: i32) {
        for down in [true, false] {
            key(pid, self.code, down, self.modifiers.flags());
            sleep(GAP);
        }
    }
}

fn key(pid: i32, code: u16, down: bool, flags: CGEventFlags) {
    let event = CGEvent::new_keyboard_event(None, code, down);
    // Without this, keys the person holds would join in.
    CGEvent::set_flags(event.as_deref(), flags);
    crate::send(event.as_deref(), pid);
}

/// Types `text` in the app `pid`. Stops early, with `false`, once `stop` says so.
pub fn type_text(pid: i32, text: &str, stop: impl Fn() -> bool) -> bool {
    for piece in pieces(text) {
        if stop() {
            return false;
        }
        match piece {
            Piece::Key(code) => {
                key(pid, code, true, CGEventFlags::empty());
                sleep(GAP);
                key(pid, code, false, CGEventFlags::empty());
            }
            Piece::Text(units) => {
                for down in [true, false] {
                    let event = CGEvent::new_keyboard_event(None, 0, down);
                    CGEvent::set_flags(event.as_deref(), CGEventFlags::empty());
                    unsafe {
                        CGEvent::keyboard_set_unicode_string(
                            event.as_deref(),
                            units.len() as _,
                            units.as_ptr(),
                        );
                    }
                    crate::send(event.as_deref(), pid);
                }
            }
        }
        sleep(GAP);
    }
    true
}

#[derive(Debug, PartialEq)]
enum Piece {
    Key(u16),
    Text(Vec<u16>),
}

fn pieces(text: &str) -> Vec<Piece> {
    let mut out = Vec::new();
    let mut units: Vec<u16> = Vec::new();
    let text = text.replace("\r\n", "\n");
    for letter in text.chars() {
        let code = match letter {
            '\n' | '\r' => Some(36),
            '\t' => Some(48),
            _ => None,
        };
        // A character stays in one event, or the app would get half of it.
        if !units.is_empty() && (code.is_some() || units.len() + letter.len_utf16() > CHUNK) {
            out.push(Piece::Text(std::mem::take(&mut units)));
        }
        match code {
            Some(code) => out.push(Piece::Key(code)),
            None => units.extend_from_slice(letter.encode_utf16(&mut [0; 2])),
        }
    }
    if !units.is_empty() {
        out.push(Piece::Text(units));
    }
    out
}

/// Key codes of the keys that have a name.
fn named(name: &str) -> Option<u16> {
    Some(match name {
        "return" | "enter" => 36,
        "tab" => 48,
        "space" => 49,
        "delete" | "backspace" => 51,
        "escape" | "esc" => 53,
        "forwarddelete" | "forward_delete" | "del" => 117,
        "home" => 115,
        "end" => 119,
        "pageup" | "page_up" | "prior" => 116,
        "pagedown" | "page_down" | "next" => 121,
        "left" => 123,
        "right" => 124,
        "down" => 125,
        "up" => 126,
        "kp_enter" => 76,
        "plus" => 24,
        "minus" => 27,
        "f1" => 122,
        "f2" => 120,
        "f3" => 99,
        "f4" => 118,
        "f5" => 96,
        "f6" => 97,
        "f7" => 98,
        "f8" => 100,
        "f9" => 101,
        "f10" => 109,
        "f11" => 103,
        "f12" => 111,
        _ => return None,
    })
}

/// The key that prints `letter` on a US keyboard, and whether Shift is held for it.
fn printed(letter: char) -> Option<(u16, bool)> {
    const PLAIN: [(char, char, u16); 47] = [
        ('a', 'A', 0),
        ('s', 'S', 1),
        ('d', 'D', 2),
        ('f', 'F', 3),
        ('h', 'H', 4),
        ('g', 'G', 5),
        ('z', 'Z', 6),
        ('x', 'X', 7),
        ('c', 'C', 8),
        ('v', 'V', 9),
        ('b', 'B', 11),
        ('q', 'Q', 12),
        ('w', 'W', 13),
        ('e', 'E', 14),
        ('r', 'R', 15),
        ('y', 'Y', 16),
        ('t', 'T', 17),
        ('1', '!', 18),
        ('2', '@', 19),
        ('3', '#', 20),
        ('4', '$', 21),
        ('6', '^', 22),
        ('5', '%', 23),
        ('=', '+', 24),
        ('9', '(', 25),
        ('7', '&', 26),
        ('-', '_', 27),
        ('8', '*', 28),
        ('0', ')', 29),
        (']', '}', 30),
        ('o', 'O', 31),
        ('u', 'U', 32),
        ('[', '{', 33),
        ('i', 'I', 34),
        ('p', 'P', 35),
        ('l', 'L', 37),
        ('j', 'J', 38),
        ('\'', '"', 39),
        ('k', 'K', 40),
        (';', ':', 41),
        ('\\', '|', 42),
        (',', '<', 43),
        ('/', '?', 44),
        ('n', 'N', 45),
        ('m', 'M', 46),
        ('.', '>', 47),
        ('`', '~', 50),
    ];
    PLAIN.iter().find_map(|&(plain, shifted, code)| {
        (letter == plain || letter == shifted).then_some((code, letter == shifted))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn combo(text: &str) -> Combo {
        Combo::parse(text).unwrap()
    }

    // spec: accessos.R-002
    #[test]
    fn reads_combinations() {
        let new = combo("cmd+shift+n");
        assert!(new.modifiers.command && new.modifiers.shift && !new.modifiers.option);
        assert_eq!(new.code, 45);
        assert_eq!(combo("super+S"), combo("cmd+s"));
        assert_eq!(combo("Return").code, 36);
        assert_eq!(combo("ctrl+alt+Delete").code, 51);
        assert_eq!(combo("A"), combo("shift+a"));
    }

    #[test]
    fn a_plus_sign_can_be_the_key() {
        assert_eq!(combo("cmd++").code, 24);
        assert!(combo("cmd++").modifiers.command);
        assert_eq!(combo("+"), combo("shift+="));
    }

    #[test]
    fn refuses_what_is_no_key() {
        for text in ["", "hyper+a", "cmd+nope", "é"] {
            assert!(Combo::parse(text).is_err(), "{text:?}");
        }
        assert!(Modifiers::parse("ctrl+x").is_err());
    }

    #[test]
    fn knows_which_keys_write_text() {
        assert!(combo("a").types_a_character());
        assert!(combo("shift+a").types_a_character());
        assert!(combo("space").types_a_character());
        assert!(!combo("cmd+a").types_a_character());
        assert!(!combo("Return").types_a_character());
    }

    #[test]
    fn splits_text_into_events_without_cutting_a_character() {
        let text = format!("{}😀\r\nb\t", "a".repeat(19));
        let pieces = pieces(&text);
        assert_eq!(
            pieces,
            [
                Piece::Text(vec![97; 19]),
                Piece::Text("😀".encode_utf16().collect()),
                Piece::Key(36),
                Piece::Text(vec![98]),
                Piece::Key(48),
            ]
        );
    }
}
