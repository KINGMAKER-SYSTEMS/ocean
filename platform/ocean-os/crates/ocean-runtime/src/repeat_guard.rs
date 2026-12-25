//! Notice when a model repeats the same tool round and stop it early.
//!
//! A round "repeats" when the model made exactly the same tool calls (names and
//! arguments) and got exactly the same results as the previous round, except for
//! what is new in every bash result: the output of a timed-out command, and the
//! process and log of one that still runs in the background. What the owner's
//! hooks say beside a result does not count either. After
//! [`NOTE_AFTER`] identical rounds in a row a runtime note tells the model it is
//! looping; after [`SYNTHESIZE_AFTER`] the loop switches to the final synthesis
//! round, as at the step limit, for the rest of the turn. Nothing is rewritten
//! in the transcript and no tool is run or skipped by this guard.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use ocean_agent_sdk::turn_notes::is_hook_context;
use ocean_protocol::{Content, Message, ToolResultMessage};

use crate::tools::bash::{BACKGROUND, TIMED_OUT};

const NOTE_AFTER: u32 = 3;
pub(crate) const SYNTHESIZE_AFTER: u32 = 6;
/// A round whose tools ran at least this long is waiting on real work (a
/// build, a subagent, a `sleep` before a status check), not looping, so it
/// resets the count instead of adding to it.
pub(crate) const WAITING_ROUND: std::time::Duration = std::time::Duration::from_secs(10);

const LOOP_NOTE: &str = "your last tool calls repeated the same calls with the same results \
several times in a row. Repeating them again will not change the outcome. Try a different \
approach, or reply to the user with what you have.";

/// Closing sentence for a reply cut short by the guard (instead of the
/// step-limit sentence). The turn's machine stop reason is
/// [`crate::agent_loop::STOP_REASON_REPEAT`].
pub(crate) const LOOP_STOP_NOTE: &str = "I stopped because the same step kept repeating.";

#[derive(Default)]
pub(crate) struct RepeatGuard {
    last: Option<u64>,
    count: u32,
    noted: bool,
}

impl RepeatGuard {
    /// Record the round that ends `messages` (its assistant tool calls and the
    /// tool results after them). Returns how many identical rounds in a row,
    /// including this one; 0 when the tail is not a tool round, or when the
    /// round's tools took at least [`WAITING_ROUND`] (`waited`) and at least
    /// one of them succeeded. A slow round where every call failed (a timeout
    /// to a dead host, a hung server) is not waiting on progress, so it still
    /// counts as a repeat.
    pub(crate) fn observe(&mut self, messages: &[Message], waited: bool) -> u32 {
        let waiting = waited && !round_all_errors(messages);
        let signature = round_signature(messages).filter(|_| !waiting);
        self.count = match signature {
            Some(_) if signature == self.last => self.count + 1,
            Some(_) => 1,
            None => 0,
        };
        self.last = signature;
        self.noted &= self.count >= NOTE_AFTER;
        self.count
    }

    /// The advice due once the count has reached [`NOTE_AFTER`]: given one time,
    /// and again only after the count has dropped below that.
    pub(crate) fn take_note(&mut self) -> Option<&'static str> {
        let due = self.count >= NOTE_AFTER && !self.noted;
        self.noted |= due;
        due.then_some(LOOP_NOTE)
    }
}

/// True when the round ending `messages` has tool results and every one is an error.
fn round_all_errors(messages: &[Message]) -> bool {
    let mut results = 0usize;
    for message in messages.iter().rev() {
        match message {
            Message::ToolResult(result) if result.is_error => results += 1,
            Message::ToolResult(_) => return false,
            _ => break,
        }
    }
    results > 0
}

/// The part of a result that counts. Of a timed-out bash command that is the
/// text up to the end of the timeout sentence: the output after it can hold a
/// time or a new artifact id although nothing else changed. With a background
/// process, it is the text up to the note on it, which names its process group
/// and log.
fn compared<'a>(result: &ToolResultMessage, text: &'a str) -> &'a str {
    if result.tool_name != "bash" {
        return text;
    }
    let timed_out = || {
        let sentence = text.find(TIMED_OUT).filter(|_| result.is_error)?;
        Some(sentence + text[sentence..].find('\n')?)
    };
    let in_background = || {
        let trailer = text.rfind("\n[exit ")?;
        Some(trailer + text[trailer..].find(BACKGROUND)?)
    };
    let end = timed_out().or_else(in_background);
    &text[..end.unwrap_or(text.len())]
}

fn round_signature(messages: &[Message]) -> Option<u64> {
    let mut hasher = DefaultHasher::new();
    let mut results = 0usize;
    for message in messages.iter().rev() {
        match message {
            Message::ToolResult(result) => {
                results += 1;
                result.tool_name.hash(&mut hasher);
                result.is_error.hash(&mut hasher);
                for content in &result.content {
                    let text = content.as_text().unwrap_or("<non-text>");
                    if is_hook_context(text) {
                        continue;
                    }
                    compared(result, text).hash(&mut hasher);
                }
            }
            Message::Assistant(assistant) if results > 0 => {
                for content in &assistant.content {
                    if let Content::ToolCall {
                        name, arguments, ..
                    } = content
                    {
                        name.hash(&mut hasher);
                        arguments.to_string().hash(&mut hasher);
                    }
                }
                return Some(hasher.finish());
            }
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_protocol::{AssistantMessage, StopReason, ToolResultMessage, Usage};
    use serde_json::json;

    fn round(args: serde_json::Value, result: &str) -> Vec<Message> {
        vec![
            Message::Assistant(AssistantMessage {
                content: vec![Content::ToolCall {
                    id: "c".into(),
                    name: "read".into(),
                    arguments: args,
                    thought_signature: None,
                }],
                api: "t".into(),
                provider: "t".into(),
                model: "t".into(),
                usage: Usage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                native_run: None,
                timestamp: 0,
            }),
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "c".into(),
                tool_name: "read".into(),
                content: vec![Content::text(result)],
                is_error: false,
                timestamp: 0,
            }),
        ]
    }

    #[test]
    fn identical_rounds_count_up_and_any_change_resets() {
        let mut guard = RepeatGuard::default();
        let mut history = vec![Message::user_text("go")];
        for expected in 1..=4 {
            history.extend(round(json!({"path": "a"}), "same"));
            assert_eq!(guard.observe(&history, false), expected);
        }
        history.extend(round(json!({"path": "b"}), "same"));
        assert_eq!(
            guard.observe(&history, false),
            1,
            "different arguments reset"
        );
        history.extend(round(json!({"path": "b"}), "changed"));
        assert_eq!(guard.observe(&history, false), 1, "different result resets");
    }

    #[test]
    fn a_slow_round_where_every_call_failed_still_counts() {
        let mut guard = RepeatGuard::default();
        let mut history = Vec::new();
        for expected in 1..=3 {
            let mut failed = round(json!({"url": "http://dead"}), "timed out");
            if let Message::ToolResult(r) = &mut failed[1] {
                r.is_error = true;
            }
            history.extend(failed);
            assert_eq!(guard.observe(&history, true), expected);
        }
    }

    #[test]
    fn the_output_of_a_timed_out_command_does_not_reset() {
        let timed_out = |text: String| {
            let mut round = round(json!({"command": "date; sleep 60"}), &text);
            set_last_result(&mut round, |r| {
                r.tool_name = "bash".into();
                r.is_error = true;
            });
            round
        };
        for refusal in ["", "ocean: refused: rm\n\n"] {
            let mut guard = RepeatGuard::default();
            for (output, expected) in ["", "\n12:00:01\n", "\n12:00:02\n"].iter().zip(1..) {
                let round = timed_out(format!("{refusal}{TIMED_OUT} 500ms{output}"));
                assert_eq!(guard.observe(&round, true), expected);
            }
            let other = timed_out(format!("{refusal}{TIMED_OUT} 900ms\n12:00:02\n"));
            assert_eq!(guard.observe(&other, true), 1, "another time limit");
        }
        let mut guard = RepeatGuard::default();
        for output in ["12:00:01", "12:00:02"] {
            let round = timed_out(format!("ocean: refused: rm\n\n{output}"));
            assert_eq!(guard.observe(&round, false), 1, "another error");
        }
    }

    #[test]
    fn a_new_background_process_does_not_reset() {
        let mut guard = RepeatGuard::default();
        let mut started = |printed: &str, group: u32| {
            let note = format!("{BACKGROUND} is still running; stop it with: kill -- -{group}");
            let text = format!("{printed}\n[exit 0{note}; any further output goes to /{group}]");
            let mut round = round(json!({"command": "server &"}), &text);
            set_last_result(&mut round, |r| r.tool_name = "bash".into());
            guard.observe(&round, false)
        };
        assert_eq!(started("listening", 70), 1);
        assert_eq!(started("listening", 71), 2);
        assert_eq!(started("listening", 72), 3);
        assert_eq!(started("port in use", 73), 1, "another output");
    }

    #[test]
    fn a_slow_round_is_waiting_and_resets() {
        let mut guard = RepeatGuard::default();
        let mut history = Vec::new();
        for _ in 0..5 {
            history.extend(round(json!({"cmd": "status"}), "still running"));
            guard.observe(&history, false);
        }
        assert_eq!(guard.count, 5);
        history.extend(round(json!({"cmd": "status"}), "still running"));
        assert_eq!(guard.observe(&history, true), 0, "a slow poll resets");
        history.extend(round(json!({"cmd": "status"}), "still running"));
        assert_eq!(guard.observe(&history, false), 1);
    }

    #[test]
    fn a_tail_that_is_not_a_tool_round_resets() {
        let mut guard = RepeatGuard::default();
        let mut history = round(json!({}), "x");
        assert_eq!(guard.observe(&history, false), 1);
        history.push(Message::user_text("new instruction"));
        assert_eq!(guard.observe(&history, false), 0);
        assert_eq!(guard.count, 0);
    }

    #[test]
    fn the_note_is_due_once_per_run_of_repeats() {
        let mut guard = RepeatGuard::default();
        let mut history = Vec::new();
        let mut observe = |guard: &mut RepeatGuard, result: &str| {
            history.extend(round(json!({}), result));
            guard.observe(&history, false);
        };
        for _ in 1..NOTE_AFTER {
            observe(&mut guard, "same");
            assert_eq!(guard.take_note(), None);
        }
        observe(&mut guard, "same");
        observe(&mut guard, "same");
        assert_eq!(
            guard.take_note(),
            Some(LOOP_NOTE),
            "still due a round later"
        );
        assert_eq!(guard.take_note(), None);
        observe(&mut guard, "same");
        assert_eq!(guard.take_note(), None, "the same run gets no second note");

        for _ in 0..NOTE_AFTER {
            observe(&mut guard, "changed");
        }
        assert_eq!(guard.take_note(), Some(LOOP_NOTE), "a new run gets its own");
    }

    fn tool_result(name: &str, text: &str, is_error: bool) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: "c".into(),
            tool_name: name.into(),
            content: vec![Content::text(text)],
            is_error,
            timestamp: 0,
        })
    }

    fn set_last_result(messages: &mut [Message], f: impl FnOnce(&mut ToolResultMessage)) {
        match messages.last_mut() {
            Some(Message::ToolResult(r)) => f(r),
            _ => panic!("round must end in a tool result"),
        }
    }

    #[test]
    fn round_all_errors_needs_trailing_results_and_all_of_them_failed() {
        assert!(!round_all_errors(&[]), "empty slice");
        let mut ending_in_assistant = round(json!({}), "x");
        set_last_result(&mut ending_in_assistant, |r| r.is_error = true);
        ending_in_assistant.push(round(json!({}), "x").remove(0));
        assert!(!round_all_errors(&ending_in_assistant), "assistant tail");

        let mut all_failed = round(json!({}), "x");
        all_failed.push(tool_result("read", "boom", true));
        set_last_result(&mut all_failed[..2], |r| r.is_error = true);
        assert!(
            round_all_errors(&all_failed),
            "every trailing result failed"
        );

        all_failed.push(tool_result("read", "fine", false));
        assert!(!round_all_errors(&all_failed), "one ok result");

        let mut ok_then_error = round(json!({}), "x");
        ok_then_error.push(tool_result("read", "boom", true));
        assert!(!round_all_errors(&ok_then_error), "earlier ok result");
    }

    #[test]
    fn round_signature_is_none_without_trailing_tool_results() {
        assert_eq!(round_signature(&[]), None);
        assert_eq!(round_signature(&[Message::user_text("hi")]), None);
        let mut tail = round(json!({}), "x");
        tail.push(Message::user_text("next"));
        assert_eq!(round_signature(&tail), None);
        tail.truncate(1);
        assert_eq!(round_signature(&tail), None, "assistant without results");
    }

    #[test]
    fn round_signature_is_stable_and_sensitive_to_every_field() {
        let base = round_signature(&round(json!({"path": "a"}), "same"));
        assert!(base.is_some());
        assert_eq!(base, round_signature(&round(json!({"path": "a"}), "same")));

        let args = round_signature(&round(json!({"path": "b"}), "same"));
        assert!(args.is_some() && args != base, "arguments");
        let text = round_signature(&round(json!({"path": "a"}), "other"));
        assert!(text.is_some() && text != base, "result text");

        let mut error = round(json!({"path": "a"}), "same");
        set_last_result(&mut error, |r| r.is_error = true);
        let error = round_signature(&error);
        assert!(error.is_some() && error != base, "is_error");

        let mut renamed = round(json!({"path": "a"}), "same");
        if let Message::Assistant(a) = &mut renamed[0] {
            if let Content::ToolCall { name, .. } = &mut a.content[0] {
                *name = "write".into();
            }
        }
        let renamed = round_signature(&renamed);
        assert!(renamed.is_some() && renamed != base, "call name");

        let mut tool = round(json!({"path": "a"}), "same");
        set_last_result(&mut tool, |r| r.tool_name = "write".into());
        let tool = round_signature(&tool);
        assert!(tool.is_some() && tool != base, "result tool name");
    }
}
