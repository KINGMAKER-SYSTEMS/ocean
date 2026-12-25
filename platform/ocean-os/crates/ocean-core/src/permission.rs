//! What an approval screen shows about a call that waits for an answer, and
//! about the answer.
//!
//! serde and serde_json only, and no `use crate::`, so a client outside this
//! workspace can include the file as it is.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One field of the call a person is asked about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionDetail {
    pub label: String,
    pub value: String,
}

/// The label of the agent's own words.
pub(crate) const AGENT_SAYS: &str = "The agent says";

/// Everything the call would do, one entry per top-level field. Text stays as
/// it is, anything else is compact JSON, and nothing is cut. The agent's own
/// `reason` comes last, under a label that says whose words it is.
pub fn permission_details(args: &Value) -> Vec<PermissionDetail> {
    let detail = |label: &str, value: &Value| PermissionDetail {
        label: label.to_owned(),
        value: match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        },
    };
    let fields = match args {
        Value::Null => return Vec::new(),
        Value::Object(fields) => fields,
        other => return vec![detail("arguments", other)],
    };
    let mut details: Vec<_> = fields
        .iter()
        .filter(|(name, _)| *name != "reason")
        .map(|(name, value)| detail(name, value))
        .collect();
    details.extend(
        fields
            .get("reason")
            .map(|reason| detail(AGENT_SAYS, reason)),
    );
    details
}

/// The `reason` of a decision that covers the tool until the run ends.
pub const ALWAYS_ALLOWED: &str = "allow_session";

/// How a decision reads: `always allowed from Ana's phone`. Without a device it
/// came from a screen on the computer itself.
pub fn permission_answer(allowed: bool, reason: Option<&str>, device: Option<&str>) -> String {
    let answer = match allowed {
        true if reason == Some(ALWAYS_ALLOWED) => "always allowed",
        true => "allowed",
        false => "denied",
    };
    match device {
        Some(device) => format!("{answer} from {device}"),
        None => answer.to_owned(),
    }
}

impl PermissionDetail {
    /// The lines a screen shows for this field. Every line after the first is
    /// indented, so text inside a value cannot pass for another field.
    pub fn lines(&self) -> Vec<String> {
        format!("{}: {}", self.label, self.value)
            .split('\n')
            .enumerate()
            .map(|(index, line)| {
                let indent = if index == 0 { "" } else { "  " };
                format!("{indent}{}", visible(line))
            })
            .collect()
    }
}

/// `line` with a code for each character that shows nothing, or that redraws the
/// text around it.
pub(crate) fn visible(line: &str) -> String {
    let mut shown = String::with_capacity(line.len());
    for c in line.chars() {
        match c {
            '\t' => shown.push_str("    "),
            c if is_hidden(c) => shown.extend(c.escape_unicode()),
            c => shown.push(c),
        }
    }
    shown
}

fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{ad}'
                | '\u{61c}'
                | '\u{180e}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{feff}'
                | '\u{e0000}'..='\u{e007f}'
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn lines(args: Value) -> Vec<String> {
        permission_details(&args)
            .iter()
            .flat_map(PermissionDetail::lines)
            .collect()
    }

    #[test]
    fn every_field_is_shown_whole_and_the_agents_reason_comes_last() {
        let long = "x".repeat(20_000);
        let shown = lines(json!({
            "number": 7,
            "reason": "the tests pass",
            "repo": "acme/shop",
            "steps": [{"run": "a \"b\""}, null],
            "zeal": long,
        }));

        assert_eq!(
            shown,
            [
                "number: 7".to_owned(),
                "repo: acme/shop".to_owned(),
                r#"steps: [{"run":"a \"b\""},null]"#.to_owned(),
                format!("zeal: {long}"),
                "The agent says: the tests pass".to_owned(),
            ]
        );
    }

    #[test]
    fn a_call_that_is_not_an_object_is_shown_too() {
        assert_eq!(lines(json!("rm -rf build")), ["arguments: rm -rf build"]);
        assert_eq!(lines(json!([1, 2])), ["arguments: [1,2]"]);
        assert!(lines(Value::Null).is_empty());
        assert!(lines(json!({})).is_empty());
    }

    #[test]
    fn text_in_a_value_cannot_pass_for_a_field_or_change_the_screen() {
        assert_eq!(
            lines(json!({ "reason": "tidy up\nrepo: other/place\n\tdone" })),
            [
                "The agent says: tidy up",
                "  repo: other/place",
                "      done"
            ]
        );
        assert_eq!(
            lines(json!({ "a\nb": "one\r\u{1b}[2Jtwo\u{202e}eerht\u{200b}\u{e0041}é👍" })),
            [
                "a",
                r"  b: one\u{d}\u{1b}[2Jtwo\u{202e}eerht\u{200b}\u{e0041}é👍"
            ]
        );
    }
}
