//! A parsed line as the action it asks for. The source has a second parser
//! here; this reads the [`Command`] of `crate::lines` instead, so the line the
//! rules checked and the line that runs are the same one.

use serde_json::Value;

use crate::gate;
use crate::lines::commands::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    Move {
        x: i64,
        y: i64,
    },
    Click {
        x: i64,
        y: i64,
        button: Button,
        count: u32,
    },
    Double {
        x: i64,
        y: i64,
    },
    Drag {
        x1: i64,
        y1: i64,
        x2: i64,
        y2: i64,
    },
    Scroll {
        x: i64,
        y: i64,
        dx: i64,
        dy: i64,
    },
    Type {
        text: String,
    },
    Press {
        keys: Vec<String>,
    },
    /// A key, or `mouse_left`, `mouse_right`, `mouse_middle`.
    Hold {
        key: String,
    },
    /// As `Hold`, or `all`.
    Release {
        key: String,
    },
    Wait {
        ms: u64,
    },
    PressElement {
        n: u32,
    },
    TypeElement {
        n: u32,
        text: String,
    },
    FocusElement {
        n: u32,
    },
    /// Open or bring forward an app, or open a folder, by name. Posts no input
    /// events, but it acts.
    Open {
        target: String,
    },
    /// say, done, note, task, inspect, point: nothing is posted.
    NoInput {
        verb: String,
    },
}

impl Line {
    pub fn posts_input(&self) -> bool {
        !matches!(self, Line::NoInput { .. } | Line::Wait { .. })
    }
}

/// The action of a parsed command. A verb or an argument this does not know is
/// an error, never a guess.
pub fn from_command(c: &Command) -> Result<Line, String> {
    let bad = |k: &str| format!("bad_command: {} without a usable {k}", c.verb);
    let int = |k: &str| c.args.get(k).and_then(Value::as_i64).ok_or_else(|| bad(k));
    let string = |k: &str| {
        c.args
            .get(k)
            .and_then(Value::as_str)
            .map(String::from)
            .ok_or_else(|| bad(k))
    };
    let element = || u32::try_from(int("el")?).map_err(|_| bad("el"));
    let button = || match string("button")?.as_str() {
        "left" => Ok(Button::Left),
        "right" => Ok(Button::Right),
        "middle" => Ok(Button::Middle),
        _ => Err(bad("button")),
    };
    let held = || match string("key")? {
        k if k == "mouse" => Ok::<_, String>(format!("mouse_{}", string("button")?)),
        k => Ok(k),
    };
    Ok(match c.verb.as_str() {
        "move" => Line::Move {
            x: int("x")?,
            y: int("y")?,
        },
        "click" => Line::Click {
            x: int("x")?,
            y: int("y")?,
            button: button()?,
            count: u32::try_from(int("count")?).map_err(|_| bad("count"))?,
        },
        "double" => Line::Double {
            x: int("x")?,
            y: int("y")?,
        },
        "drag" => Line::Drag {
            x1: int("x1")?,
            y1: int("y1")?,
            x2: int("x2")?,
            y2: int("y2")?,
        },
        "scroll" => Line::Scroll {
            x: int("x")?,
            y: int("y")?,
            dx: int("dx")?,
            dy: int("dy")?,
        },
        "type" => Line::Type { text: string("text")? },
        "press" => Line::Press {
            keys: c
                .args
                .get("keys")
                .and_then(Value::as_array)
                .and_then(|keys| keys.iter().map(|k| k.as_str().map(String::from)).collect())
                .ok_or_else(|| bad("keys"))?,
        },
        "hold" => Line::Hold { key: held()? },
        "release" => Line::Release { key: held()? },
        "wait" => Line::Wait {
            ms: u64::try_from(int("ms")?).map_err(|_| bad("ms"))?,
        },
        "open" => Line::Open {
            target: string("text")?,
        },
        "el_press" => Line::PressElement { n: element()? },
        "el_type" => Line::TypeElement {
            n: element()?,
            text: string("text")?,
        },
        "el_focus" => Line::FocusElement { n: element()? },
        "inspect" | "say" | "done" | "task" | "note" | "point" | "point_at" | "el_point" => {
            Line::NoInput { verb: c.verb.clone() }
        }
        // Drawing on the screen and `copy` have no backend.
        other => return Err(format!("bad_command: {other} is not supported here yet")),
    })
}

/// The part of a command the safety rules read.
pub fn for_gate(c: &Command) -> gate::Command {
    let string = |k: &str| c.args.get(k).and_then(Value::as_str).map(String::from);
    gate::Command {
        verb: c.verb.clone(),
        text: string("text"),
        keys: c
            .args
            .get("keys")
            .and_then(Value::as_array)
            .map(|keys| keys.iter().filter_map(|k| k.as_str().map(String::from)).collect()),
        key: string("key"),
        modifier: c.args.get("modifier").and_then(Value::as_bool),
    }
}

/// One line as an action, for the tests of this module's neighbours.
#[cfg(test)]
pub(crate) fn parse(line: &str) -> Result<Line, String> {
    use crate::lines::commands::{Parsed, parse_line};
    match parse_line(line, None, None, 0, None, false) {
        Some(Parsed::Command(c)) => from_command(&c),
        Some(Parsed::Rejected(r)) => Err(r.reason),
        None => Err("not a command".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_of_line_becomes_its_action() {
        let left = Button::Left;
        for (line, want) in [
            ("move 1 2", Line::Move { x: 1, y: 2 }),
            (
                "click 1 2 right x2",
                Line::Click {
                    x: 1,
                    y: 2,
                    button: Button::Right,
                    count: 2,
                },
            ),
            (
                "click 1 2",
                Line::Click {
                    x: 1,
                    y: 2,
                    button: left,
                    count: 1,
                },
            ),
            ("double 1 2", Line::Double { x: 1, y: 2 }),
            (
                "drag 1 2 3 4",
                Line::Drag {
                    x1: 1,
                    y1: 2,
                    x2: 3,
                    y2: 4,
                },
            ),
            (
                "scroll 1 2 0 120",
                Line::Scroll {
                    x: 1,
                    y: 2,
                    dx: 0,
                    dy: 120,
                },
            ),
            (r#"type "hi""#, Line::Type { text: "hi".into() }),
            (
                "press cmd+t",
                Line::Press {
                    keys: vec!["cmd".into(), "t".into()],
                },
            ),
            (
                "hold mouse right",
                Line::Hold {
                    key: "mouse_right".into(),
                },
            ),
            (
                "release mouse",
                Line::Release {
                    key: "mouse_left".into(),
                },
            ),
            ("release all", Line::Release { key: "all".into() }),
            ("wait 5", Line::Wait { ms: 5 }),
            (r#"open "Notes""#, Line::Open { target: "Notes".into() }),
            (r#"say "hi""#, Line::NoInput { verb: "say".into() }),
        ] {
            assert_eq!(parse(line), Ok(want), "{line}");
        }
    }

    #[test]
    fn a_line_with_no_backend_says_so() {
        for line in ["box 1 2 30 40", "copy 0 0 50 50"] {
            assert!(parse(line).unwrap_err().contains("not supported here yet"), "{line}");
        }
    }
}
