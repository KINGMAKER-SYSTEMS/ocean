//! Key names and combos for `browser_key`, such as `Enter` or `Ctrl+A`.
//!
//! Pure, and compiled without a browser backend. Anything that is not a known
//! key is an error: it must never end up typed into the page.

/// One key press with the modifiers held around it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyChord {
    /// The key as the browser names it: `Enter`, `a`, `!`.
    pub key: String,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
}

/// Lower-case spelling, then the browser's name.
const NAMED: &[(&str, &str)] = &[
    ("enter", "Enter"),
    ("return", "Enter"),
    ("tab", "Tab"),
    ("escape", "Escape"),
    ("esc", "Escape"),
    ("backspace", "Backspace"),
    ("delete", "Delete"),
    ("del", "Delete"),
    ("insert", "Insert"),
    ("space", " "),
    ("arrowup", "ArrowUp"),
    ("up", "ArrowUp"),
    ("arrowdown", "ArrowDown"),
    ("down", "ArrowDown"),
    ("arrowleft", "ArrowLeft"),
    ("left", "ArrowLeft"),
    ("arrowright", "ArrowRight"),
    ("right", "ArrowRight"),
    ("home", "Home"),
    ("end", "End"),
    ("pageup", "PageUp"),
    ("pagedown", "PageDown"),
    ("contextmenu", "ContextMenu"),
    ("capslock", "CapsLock"),
    ("numlock", "NumLock"),
    ("scrolllock", "ScrollLock"),
    ("printscreen", "PrintScreen"),
    ("pause", "Pause"),
    ("f1", "F1"),
    ("f2", "F2"),
    ("f3", "F3"),
    ("f4", "F4"),
    ("f5", "F5"),
    ("f6", "F6"),
    ("f7", "F7"),
    ("f8", "F8"),
    ("f9", "F9"),
    ("f10", "F10"),
    ("f11", "F11"),
    ("f12", "F12"),
];

/// A US keyboard's plain characters, and what Shift makes of each.
const PLAIN: &str = "`1234567890-=[]\\;',./";
const SHIFTED: &str = "~!@#$%^&*()_+{}|:\"<>?";

/// Read a key name or a combo. Letter case does not matter for names, and
/// nothing is guessed: `entr` or `Ctrl+Foo` is an error.
pub fn parse_key(input: &str) -> Result<KeyChord, String> {
    let unknown = || {
        format!(
            "unknown key {input:?}; use a name like Enter, Tab, Escape, Backspace or ArrowDown, \
             one character, or a combo like Ctrl+A (modifiers: Ctrl, Shift, Alt, Cmd)"
        )
    };
    let mut chars = input.chars();
    // A lone space is the space bar, not an empty name.
    let trimmed = if input == " " { input } else { input.trim() };
    if let (Some(only), None) = (chars.next(), chars.next()) {
        return printable(only).map(plain).ok_or_else(unknown);
    }
    // The last `+` is the plus key in `+` and `Ctrl++`.
    let (held, key) = match trimmed.strip_suffix("++") {
        Some(held) => (Some(held), "+"),
        None => match trimmed.rsplit_once('+') {
            Some((held, key)) if trimmed != "+" => (Some(held), key),
            _ => (None, trimmed),
        },
    };
    let mut chord = KeyChord::default();
    for name in held.iter().flat_map(|held| held.split('+')) {
        let modifier = match name.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" => &mut chord.ctrl,
            "shift" => &mut chord.shift,
            "alt" | "option" => &mut chord.alt,
            "meta" | "cmd" | "command" | "super" | "win" => &mut chord.meta,
            _ => return Err(unknown()),
        };
        if std::mem::replace(modifier, true) {
            return Err(unknown());
        }
    }
    let key = key.trim();
    let mut chars = key.chars();
    chord.key = match (chars.next(), chars.next()) {
        (Some(only), None) => {
            let only = printable(only).ok_or_else(unknown)?;
            // With a modifier held, the letter's case follows Shift alone.
            match held {
                Some(_) if chord.shift => shifted(only),
                Some(_) => only.to_ascii_lowercase(),
                None => only,
            }
            .to_string()
        }
        _ => {
            let name = key.to_ascii_lowercase();
            let known = NAMED.iter().find(|(spelling, _)| *spelling == name);
            known.ok_or_else(unknown)?.1.to_owned()
        }
    };
    Ok(chord)
}

fn plain(key: char) -> KeyChord {
    KeyChord {
        key: key.to_string(),
        ..KeyChord::default()
    }
}

fn printable(key: char) -> Option<char> {
    (key == ' ' || key.is_ascii_graphic()).then_some(key)
}

fn shifted(key: char) -> char {
    PLAIN
        .find(key)
        .and_then(|at| SHIFTED[at..].chars().next())
        .unwrap_or_else(|| key.to_ascii_uppercase())
}

/// Every name in the table, as the browser spells it.
#[cfg(all(test, feature = "legacy-chromium"))]
pub(crate) fn names() -> impl Iterator<Item = String> {
    NAMED.iter().map(|(_, key)| (*key).to_owned())
}

/// The editing command behind a common shortcut. macOS ignores the shortcut
/// itself when a program sends it, so the command goes along with the key.
pub fn edit_command(chord: &KeyChord) -> Option<&'static str> {
    if chord.alt || !(chord.ctrl || chord.meta) {
        return None;
    }
    match (chord.key.as_str(), chord.shift) {
        ("a", false) => Some("selectAll"),
        ("c", false) => Some("copy"),
        ("v", false) => Some("paste"),
        ("x", false) => Some("cut"),
        ("z", false) => Some("undo"),
        ("Z", true) => Some("redo"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `C`trl, `S`hift, `A`lt and `M`eta, then the key.
    fn read(input: &str) -> String {
        let chord = parse_key(input).unwrap_or_else(|error| panic!("{error}"));
        let mut held = String::new();
        for (on, letter) in [
            (chord.ctrl, 'C'),
            (chord.shift, 'S'),
            (chord.alt, 'A'),
            (chord.meta, 'M'),
        ] {
            if on {
                held.push(letter);
            }
        }
        format!("{held}:{}", chord.key)
    }

    #[test]
    fn names_and_combos_are_read_in_any_letter_case() {
        for (input, expected) in [
            ("enter", ":Enter"),
            ("ENTER", ":Enter"),
            (" Enter ", ":Enter"),
            ("esc", ":Escape"),
            ("PageDown", ":PageDown"),
            ("f12", ":F12"),
            ("space", ": "),
            (" ", ": "),
            ("a", ":a"),
            ("A", ":A"),
            ("/", ":/"),
            ("+", ":+"),
            ("Ctrl+A", "C:a"),
            ("ctrl + a", "C:a"),
            ("Ctrl++", "C:+"),
            ("Cmd+Shift+T", "SM:T"),
            ("Shift+1", "S:!"),
            ("shift+/", "S:?"),
            ("Shift+enter", "S:Enter"),
            ("control+alt+delete", "CA:Delete"),
            ("Option+Super+left", "AM:ArrowLeft"),
        ] {
            assert_eq!(read(input), expected, "{input:?}");
        }
    }

    #[test]
    fn anything_else_is_an_error_that_names_real_keys() {
        for input in [
            "Foo",
            "hello",
            "entr",
            "",
            "  ",
            "é",
            "café",
            "\n",
            "Ctrl",
            "Ctrl+",
            "+A",
            "++",
            "Ctrl+Ctrl+A",
            "Ctrl+Control+A",
            "A+Ctrl",
            "Ctrl+Foo",
            "Ctrl+é",
            "Foo+A",
            "Ctrl+A+B",
        ] {
            let error = parse_key(input).expect_err(input);
            assert!(
                error.contains("Enter") && error.contains("Ctrl+A"),
                "{error}"
            );
        }
    }

    #[test]
    fn every_plain_key_has_a_shifted_one() {
        assert_eq!(PLAIN.len(), SHIFTED.len());
    }

    #[test]
    fn edit_shortcuts_carry_their_command() {
        for (input, expected) in [
            ("Cmd+A", Some("selectAll")),
            ("ctrl+c", Some("copy")),
            ("Ctrl+Z", Some("undo")),
            ("Ctrl+Shift+Z", Some("redo")),
            ("Ctrl+B", None),
            ("Ctrl+Alt+A", None),
            ("Ctrl+Shift+A", None),
            ("Shift+A", None),
            ("a", None),
        ] {
            assert_eq!(
                edit_command(&parse_key(input).unwrap()),
                expected,
                "{input}"
            );
        }
    }
}
