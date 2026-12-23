//! Key names (the `press` grammar already uses the macOS names) to virtual key
//! codes and modifier flags.
//!
//! Only keys that sit in the same place on every keyboard have a code here. A
//! character key does not: on a French keyboard the key in the US "a" position
//! types "q", so a fixed table would turn cmd+a into cmd+q. Those are looked up
//! in the user's own layout ([`super::layout`]).

const NAMED: &[(&str, u16)] = &[
    ("return", 36),
    ("enter", 36),
    ("tab", 48),
    ("space", 49),
    ("delete", 51),
    ("backspace", 51),
    ("escape", 53),
    ("esc", 53),
    ("rightcmd", 54),
    ("cmd", 55),
    ("shift", 56),
    ("capslock", 57),
    ("option", 58),
    ("alt", 58),
    ("control", 59),
    ("ctrl", 59),
    ("rightshift", 60),
    ("rightoption", 61),
    ("rightcontrol", 62),
    ("fn", 63),
    ("volumeup", 72),
    ("volumedown", 73),
    ("mute", 74),
    ("f5", 96),
    ("f6", 97),
    ("f7", 98),
    ("f3", 99),
    ("f8", 100),
    ("f9", 101),
    ("f11", 103),
    ("f10", 109),
    ("f12", 111),
    ("help", 114),
    ("home", 115),
    ("pageup", 116),
    ("forwarddelete", 117),
    ("f4", 118),
    ("end", 119),
    ("f2", 120),
    ("pagedown", 121),
    ("f1", 122),
    ("left", 123),
    ("right", 124),
    ("down", 125),
    ("up", 126),
];

pub const ESCAPE: i64 = 53;
/// Virtual key codes that type characters, on ANSI, ISO and JIS keyboards.
/// The number pad is left out: its digits are not the ones in shortcuts.
pub const CHARACTER_CODES: std::ops::RangeInclusive<u16> = 0..=50;

pub const SHIFT: u64 = 0x0002_0000;
pub const CONTROL: u64 = 0x0004_0000;
pub const OPTION: u64 = 0x0008_0000;
pub const CMD: u64 = 0x0010_0000;
/// The modifiers that change what a key or a click does.
pub const MODIFIERS: u64 = SHIFT | CONTROL | OPTION | CMD;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Code(u16),
    /// Whichever key types this on the user's layout.
    Char(char),
}

pub fn key(name: &str) -> Result<Key, String> {
    let k = name.to_ascii_lowercase();
    if let Some((_, code)) = NAMED.iter().find(|(n, _)| *n == k) {
        return Ok(Key::Code(*code));
    }
    let mut chars = k.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if !c.is_control() && !c.is_whitespace() => Ok(Key::Char(c)),
        _ => Err(format!("bad_command: unknown key: {name}")),
    }
}

/// The one name a modifier has in a chord: left and right alike, no aliases.
pub fn base(name: &str) -> String {
    let k = name.to_ascii_lowercase();
    match k.as_str() {
        "rightcmd" => "cmd",
        "rightshift" => "shift",
        "rightoption" | "alt" => "option",
        "rightcontrol" | "ctrl" => "control",
        "esc" => "escape",
        _ => return k,
    }
    .to_string()
}

pub fn flag(name: &str) -> u64 {
    match base(name).as_str() {
        "shift" => SHIFT,
        "control" => CONTROL,
        "option" => OPTION,
        "cmd" => CMD,
        "fn" => 0x0080_0000,
        _ => 0,
    }
}

pub fn flags(held: &[String]) -> u64 {
    held.iter().fold(0, |all, k| all | flag(k))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_keys_have_codes_and_characters_do_not() {
        assert_eq!(key("Return"), Ok(Key::Code(36)));
        assert_eq!(key("delete"), Ok(Key::Code(51)));
        assert_eq!(key("A"), Ok(Key::Char('a')));
        assert_eq!(key("é"), Ok(Key::Char('é')));
        assert!(key("hyper").is_err());
        assert!(key("").is_err());
        assert!(key("\n").is_err());
        assert!(key("mouse_left").is_err());
    }

    #[test]
    fn modifiers_have_flags_on_both_sides() {
        assert_eq!(flags(&["rightcmd".into(), "shift".into(), "a".into()]), CMD | SHIFT);
        assert_eq!(flag("ctrl"), CONTROL);
        assert_eq!(flag("return"), 0);
    }
}
