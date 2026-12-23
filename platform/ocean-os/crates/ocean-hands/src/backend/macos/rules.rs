//! What is never sent, what makes a double click, and what a control is called.

use crate::core::line::Button;
use crate::core::plan::PlannedEvent;

use super::keys;

const SESSION_CHORD: &str = "bad_command: system chord (lock, log out or Force Quit) is never sent";
const APP_ONLY_CHORD: &str = "bad_command: system shortcut (app search, app switcher, screenshot, Dock, VoiceOver \
     or a focus key) is not sent while keys go only to the shared app";
const SHORTCUT_TEXT: &str =
    "bad_command: text is not typed while cmd or control is held (it would run shortcuts); release them first";

/// Chords the login window handles whoever they are meant for. Sorted.
const SESSION_CHORDS: &[&[&str]] = &[
    &["cmd", "control", "q"],
    &["cmd", "q", "shift"],
    &["cmd", "option", "q", "shift"],
    &["cmd", "escape", "option"],
    &["cmd", "escape", "option", "shift"],
];

/// Shortcuts that leave the app, whichever app is in front. Sorted.
const APP_ONLY_CHORDS: &[&[&str]] = &[
    &["cmd", "space"],
    &["cmd", "option", "space"],
    &["cmd", "tab"],
    &["cmd", "shift", "tab"],
    &["cmd", "d", "option"],
    &["cmd", "f5"],
    &["cmd", "f5", "option"],
    &["control", "f2"],
    &["control", "f3"],
    &["control", "f8"],
    &["3", "cmd", "shift"],
    &["4", "cmd", "shift"],
    &["5", "cmd", "shift"],
    &["3", "cmd", "control", "shift"],
    &["4", "cmd", "control", "shift"],
    &["5", "cmd", "control", "shift"],
];

/// Why these keys, all down together, are never sent. `app_only`: the session
/// is bound to one app.
fn refused_chord(down: &[String], app_only: bool) -> Option<&'static str> {
    let mut chord: Vec<String> = down.iter().map(|k| keys::base(k)).filter(|k| k != "fn").collect();
    chord.sort();
    chord.dedup();
    let is = |list: &[&[&str]]| list.iter().any(|c| c.iter().eq(chord.iter()));
    if is(SESSION_CHORDS) {
        Some(SESSION_CHORD)
    } else if app_only && is(APP_ONLY_CHORDS) {
        Some(APP_ONLY_CHORD)
    } else {
        None
    }
}

/// Check a whole line before any of it is posted: every key is known, and at no
/// point is a refused chord down or text typed as shortcuts. `held` is what the
/// agent holds from earlier lines.
pub fn check(events: &[PlannedEvent], held: &[String], app_only: bool) -> Result<(), String> {
    let mut down = held.to_vec();
    for event in events {
        match event {
            PlannedEvent::KeyDown { key } => {
                keys::key(key)?;
                if !down.contains(key) {
                    down.push(key.clone());
                }
                if let Some(why) = refused_chord(&down, app_only) {
                    return Err(why.into());
                }
            }
            PlannedEvent::KeyUp { key } => {
                keys::key(key)?;
                down.retain(|k| k != key);
            }
            PlannedEvent::Unicode { text } => {
                if keys::flags(&down) & (keys::CMD | keys::CONTROL) != 0 {
                    return Err(SHORTCUT_TEXT.into());
                }
                if text.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\t')) {
                    return Err("bad_command: control character in text".into());
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// macOS does not count clicks itself: the second press of a double click must
/// say that it is one.
#[derive(Debug, Default)]
pub struct Clicks {
    last: Option<(Button, f64, f64, f64)>,
    count: i64,
}

impl Clicks {
    /// The system's default double-click time, in seconds.
    const WITHIN: f64 = 0.5;
    const NEAR: f64 = 4.0;

    /// The click count of a button going down at (`x`, `y`) at `t` seconds.
    pub fn press(&mut self, button: Button, x: f64, y: f64, t: f64) -> i64 {
        let again = self.last.is_some_and(|(b, lx, ly, lt)| {
            b == button && t - lt <= Self::WITHIN && (x - lx).abs() <= Self::NEAR && (y - ly).abs() <= Self::NEAR
        });
        self.count = if again { self.count + 1 } else { 1 };
        self.last = Some((button, x, y, t));
        self.count
    }

    /// The count for the button going up again.
    pub fn count(&self) -> i64 {
        self.count.max(1)
    }
}

/// The program names of terminal apps. Their text area runs what is typed, so it
/// is not called a text field.
const TERMINALS: [&str; 8] = [
    "terminal",
    "iterm2",
    "ghostty",
    "kitty",
    "alacritty",
    "wezterm-gui",
    "warp",
    "stable",
];

pub fn is_terminal(exe: &str) -> bool {
    TERMINALS.contains(&exe.to_ascii_lowercase().as_str())
}

/// A password field, whatever its role says.
pub fn is_secure(role: &str, subrole: &str) -> bool {
    role == "AXSecureTextField" || subrole == "AXSecureTextField"
}

pub fn is_dialog(role: &str, subrole: &str) -> bool {
    matches!(role, "AXSheet" | "AXDialog") || matches!(subrole, "AXDialog" | "AXSystemDialog" | "AXSheet")
}

/// The core's name for an Accessibility role.
pub fn role(role: &str, subrole: &str, terminal: bool) -> &'static str {
    match role {
        "AXRadioButton" if subrole == "AXTabButton" => "tab",
        "AXTextArea" if terminal => "terminal",
        "AXButton" | "AXMenuButton" | "AXDisclosureTriangle" => "button",
        "AXTextField" | "AXTextArea" | "AXSearchField" | "AXSecureTextField" => "field",
        "AXLink" => "link",
        "AXTab" => "tab",
        "AXMenuItem" | "AXMenuBarItem" => "menuitem",
        "AXCell" => "cell",
        "AXRow" => "row",
        "AXCheckBox" => "checkbox",
        "AXRadioButton" => "radio",
        // A pop-up button opens a menu that takes over the pointer.
        "AXComboBox" | "AXPopUpButton" => "combobox",
        "AXSlider" | "AXIncrementor" => "slider",
        "AXWebArea" => "document",
        "AXStaticText" | "AXHeading" => "text",
        "AXImage" => "image",
        "AXWindow" | "AXSheet" | "AXDialog" => "window",
        _ => "group",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn down(key: &str) -> PlannedEvent {
        PlannedEvent::KeyDown { key: key.into() }
    }
    fn up(key: &str) -> PlannedEvent {
        PlannedEvent::KeyUp { key: key.into() }
    }
    fn typed(text: &str) -> PlannedEvent {
        PlannedEvent::Unicode { text: text.into() }
    }
    fn held(keys: &[&str]) -> Vec<String> {
        keys.iter().map(|k| k.to_string()).collect()
    }

    #[test]
    fn the_chord_lists_are_sorted() {
        for chord in SESSION_CHORDS.iter().chain(APP_ONLY_CHORDS) {
            assert!(chord.is_sorted(), "{chord:?} would never match");
        }
    }

    #[test]
    fn a_chord_that_locks_or_logs_out_is_never_sent() {
        for (keys, app_only) in [(["control", "cmd", "q"], false), (["shift", "rightcmd", "Q"], true)] {
            let events: Vec<_> = keys.iter().map(|k| down(k)).collect();
            assert_eq!(check(&events, &[], app_only), Err(SESSION_CHORD.into()));
        }
        // Built up over several lines, with fn in between.
        assert_eq!(
            check(&[down("escape")], &held(&["cmd", "fn", "alt"]), false),
            Err(SESSION_CHORD.into())
        );
        // cmd+q alone quits one app: the safety rules ask a person about it.
        assert_eq!(check(&[down("cmd"), down("q")], &[], true), Ok(()));
        assert_eq!(
            check(&[down("cmd"), down("option"), up("option"), down("escape")], &[], true),
            Ok(())
        );
    }

    #[test]
    fn shortcuts_that_leave_the_app_need_the_whole_screen() {
        let spotlight = [down("cmd"), down("space")];
        assert_eq!(check(&spotlight, &[], true), Err(APP_ONLY_CHORD.into()));
        assert_eq!(check(&spotlight, &[], false), Ok(()));
    }

    #[test]
    fn text_is_not_typed_as_shortcuts() {
        assert_eq!(
            check(&[typed("q")], &held(&["rightcmd"]), false),
            Err(SHORTCUT_TEXT.into())
        );
        assert_eq!(
            check(&[down("control"), typed("c")], &[], false),
            Err(SHORTCUT_TEXT.into())
        );
        assert_eq!(
            check(&[down("cmd"), up("cmd"), typed("two\n\tlines")], &[], false),
            Ok(())
        );
        assert!(check(&[typed("a\u{1b}b")], &[], false).is_err());
        assert!(check(&[down("cmd"), down("hyper")], &[], false).is_err());
    }

    #[test]
    fn two_quick_presses_in_one_place_are_a_double_click() {
        let mut c = Clicks::default();
        assert_eq!(c.press(Button::Left, 10.0, 10.0, 0.0), 1);
        assert_eq!(c.press(Button::Left, 11.0, 10.0, 0.1), 2);
        assert_eq!(c.press(Button::Left, 11.0, 10.0, 0.2), 3);
        assert_eq!(c.count(), 3);
        assert_eq!(c.press(Button::Right, 11.0, 10.0, 0.3), 1);
        assert_eq!(c.press(Button::Right, 60.0, 10.0, 0.4), 1);
        assert_eq!(c.press(Button::Right, 60.0, 10.0, 1.4), 1);
    }

    #[test]
    fn roles_are_the_cores() {
        assert!(is_secure("AXTextField", "AXSecureTextField"));
        assert!(!is_secure("AXTextField", "AXSearchField"));
        assert_eq!(role("AXTextArea", "", false), "field");
        assert_eq!(role("AXTextArea", "", is_terminal("Terminal")), "terminal");
        assert_eq!(role("AXRadioButton", "AXTabButton", false), "tab");
        assert_eq!(role("AXSplitGroup", "", false), "group");
        assert!(is_dialog("AXWindow", "AXDialog"));
        assert!(is_dialog("AXSheet", ""));
        assert!(!is_dialog("AXWindow", "AXStandardWindow"));
    }
}
