//! Bounded, attributed read-only view of one completed turn's tool activity.
//!
//! The post-turn advisor used to see only the operator prompt and the final
//! assistant text. That hid the place defects actually live: a tool call that
//! failed, was denied, or ran against the wrong target. This module projects
//! the turn's own transcript rows — every tool call the primary agent made,
//! in order, with its outcome — into a bounded text view the advisor reads.
//!
//! It is read-only by construction: the advisor's completion is a fresh,
//! no-session, no-tools call ([`super::AgentRuntime::complete_once`]), so this
//! view is the only way it learns what the primary agent did, and it can never
//! act on what it sees. The primary turn's permission decisions are not
//! re-opened and its decision token is not inherited. [`AgentRuntime::run_prompt`]
//! projects the rows the turn itself added (from its `turn_start` boundary, so
//! no earlier turn leaks in) and the daemon renders them into the advisor's
//! user prompt beside the operator prompt and final answer.
//!
//! Bounds are byte ceilings, not a token estimate: each argument and result
//! body is cut to a fixed length with an explicit marker, and only the most
//! recent calls survive when a turn made many. Nothing here is logged.
//!
//! The review follows Oh My Pi's review-tool pattern, which hands a reviewer
//! the tool calls and outcomes of the work under review rather than only its
//! final message. Ocean's projection is original Rust over its own
//! `ocean-protocol` transcript rows; no donor source was copied.

use ocean_protocol::call_tool::with_targets;
use ocean_protocol::{Content, Message};

/// Longest rendered argument body kept for one call.
pub const ADVISOR_ACTIVITY_MAX_ARG_BYTES: usize = 1_024;
/// Longest rendered result body kept for one call.
pub const ADVISOR_ACTIVITY_MAX_RESULT_BYTES: usize = 1_024;
/// Most recent calls retained when a turn made more.
pub const ADVISOR_ACTIVITY_MAX_CALLS: usize = 48;
/// Ceiling on the whole rendered view, so one turn can never crowd out the
/// prompt and final answer the advisor also reads.
pub const ADVISOR_ACTIVITY_MAX_VIEW_BYTES: usize = 24 * 1_024;
const TRUNCATED_MARKER: &str = "…[truncated]";
const OMITTED_MARKER: &str = "[image omitted]";
/// Leading text of the synthetic error result the agent loop records for a
/// call the permission gate refused (`ocean-runtime` `agent_loop`).
const PERMISSION_DENIED_PREFIX: &str = "permission denied:";

/// One primary-agent tool call and its outcome, as the advisor reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdvisorToolActivity {
    /// Position of the call in turn order, starting at 1.
    pub index: usize,
    pub tool_name: String,
    pub arguments: String,
    pub result: Option<String>,
    pub is_error: bool,
    /// The permission gate refused the call, so no result exists.
    pub permission_denied: bool,
}

/// Rendered read-only view of the turn's tool activity. `omitted_calls` counts
/// older calls dropped by the recency bound.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdvisorActivityView {
    pub calls: Vec<AdvisorToolActivity>,
    pub omitted_calls: usize,
}

impl AdvisorActivityView {
    /// Length of the rendered view in bytes.
    pub fn rendered_len(&self) -> usize {
        self.render().len()
    }

    /// Append the calls of a later round of the same operator prompt (a
    /// stop-hook continuation), re-applying every bound so the combined view
    /// never exceeds what one turn's view may.
    pub fn extend(&mut self, later: AdvisorActivityView) {
        // Calls the bound already dropped stay counted: `finalize` only sees
        // the calls it is handed, so the running total is passed in.
        let already_omitted = self.omitted_calls + later.omitted_calls;
        for mut call in later.calls {
            // Calls are numbered in turn order from 1; the continuation's
            // first call follows this view's last.
            call.index += self.calls.len() + self.omitted_calls;
            self.calls.push(call);
        }
        *self = finalize(std::mem::take(&mut self.calls), already_omitted);
    }

    /// Plain-text rendering for the advisor's user turn.
    pub fn render(&self) -> String {
        let mut out = String::new();
        if self.calls.is_empty() {
            return out;
        }
        for call in &self.calls {
            out.push_str(&format!(
                "[{}] {}({})\n",
                call.index, call.tool_name, call.arguments
            ));
            if call.permission_denied {
                out.push_str("    permission denied; the call did not run\n");
                continue;
            }
            match &call.result {
                Some(result) if call.is_error => {
                    out.push_str(&format!("    error: {result}\n"));
                }
                Some(result) => {
                    out.push_str(&format!("    {result}\n"));
                }
                None => {
                    out.push_str("    no result was recorded for this call\n");
                }
            }
        }
        if self.omitted_calls > 0 {
            out.push_str(&format!(
                "[{omitted} earlier call(s) omitted]\n",
                omitted = self.omitted_calls
            ));
        }
        out
    }
}

/// Project the rows one turn added to a session transcript into a bounded,
/// read-only activity view.
///
/// `messages` is the turn's own slice: everything the primary agent did this
/// turn and nothing from earlier turns. Calls are matched to their results by
/// tool-call id, so a result the provider ordered out of sequence still pairs
/// with its call. A call whose result has not arrived (the turn was cut off
/// mid-call) keeps `result: None` rather than borrowing a later call's result.
pub fn advisor_activity_view(messages: &[Message]) -> AdvisorActivityView {
    // Tool-call ids are unique within a turn, so pairing keeps the id alongside
    // each call and drops it once every result has been placed.
    let mut calls: Vec<(String, AdvisorToolActivity)> = Vec::new();
    for message in with_targets(messages).iter() {
        let Message::Assistant(assistant) = message else {
            continue;
        };
        for block in &assistant.content {
            let Content::ToolCall {
                id,
                name,
                arguments,
                ..
            } = block
            else {
                continue;
            };
            calls.push((
                id.clone(),
                AdvisorToolActivity {
                    index: calls.len() + 1,
                    tool_name: name.clone(),
                    arguments: cut(arguments.to_string(), ADVISOR_ACTIVITY_MAX_ARG_BYTES),
                    result: None,
                    is_error: false,
                    permission_denied: false,
                },
            ));
        }
    }
    for message in messages {
        let Message::ToolResult(result) = message else {
            continue;
        };
        // A result answers the first call with its id that has no result yet,
        // so a provider that repeated an id still pairs each result in order.
        let Some((_, call)) = calls
            .iter_mut()
            .find(|(id, call)| id == &result.tool_call_id && call.result.is_none())
        else {
            continue;
        };
        let body = text_of(&result.content);
        call.is_error = result.is_error;
        // The runtime writes a refused call's synthetic result with this fixed
        // prefix (no tool ran), so the transcript alone identifies a denial.
        call.permission_denied = result.is_error && body.starts_with(PERMISSION_DENIED_PREFIX);
        call.result = Some(cut(body, ADVISOR_ACTIVITY_MAX_RESULT_BYTES));
    }
    finalize(calls.into_iter().map(|(_, call)| call).collect(), 0)
}

/// Apply every bound to `calls`: keep the most recent `ADVISOR_ACTIVITY_MAX_CALLS`,
/// then shrink to the view ceiling. `already_omitted` is the count of calls a
/// prior bound dropped from this turn, which the advisor must still be told
/// about.
fn finalize(calls: Vec<AdvisorToolActivity>, already_omitted: usize) -> AdvisorActivityView {
    let overflow = calls.len().saturating_sub(ADVISOR_ACTIVITY_MAX_CALLS);
    let calls: Vec<AdvisorToolActivity> = calls.into_iter().skip(overflow).collect();
    // The overall view bound is applied last, on the rendered text. Keep every
    // call's header and cut the newest-first so the end of the turn survives.
    let mut view = AdvisorActivityView {
        calls,
        omitted_calls: already_omitted + overflow,
    };
    while view.rendered_len() > ADVISOR_ACTIVITY_MAX_VIEW_BYTES && !view.calls.is_empty() {
        view.omitted_calls += 1;
        view.calls.remove(0);
    }
    view
}

fn text_of(content: &[Content]) -> String {
    let mut out = String::new();
    for block in content {
        match block {
            Content::Text { text } => out.push_str(text),
            Content::Image { .. } => out.push_str(OMITTED_MARKER),
            _ => {}
        }
    }
    out
}

/// Cut to `max_bytes` on a char boundary and mark the cut.
fn cut(text: String, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = text[..end].to_string();
    out.push_str(TRUNCATED_MARKER);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_protocol::{AssistantMessage, StopReason, ToolResultMessage};
    use serde_json::Value;

    fn assistant(blocks: Vec<Content>) -> Message {
        Message::Assistant(AssistantMessage {
            content: blocks,
            api: "test".into(),
            provider: "test".into(),
            model: "test".into(),
            usage: Default::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            native_run: None,
            timestamp: 0,
        })
    }

    fn call(id: &str, name: &str, arguments: Value) -> Content {
        Content::ToolCall {
            id: id.into(),
            name: name.into(),
            arguments,
            thought_signature: None,
        }
    }

    fn result(id: &str, name: &str, body: &str, is_error: bool) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: name.into(),
            content: vec![Content::text(body)],
            is_error,
            timestamp: 0,
        })
    }

    #[test]
    fn view_shows_a_failed_call_the_final_answer_omits() {
        let messages = [
            Message::user_text("fix the build"),
            assistant(vec![call(
                "a",
                "edit",
                serde_json::json!({"path": "src/lib.rs"}),
            )]),
            result("a", "edit", "No matching hashline tag found.", true),
            assistant(vec![Content::text("Done — the build is fixed.")]),
        ];

        let view = advisor_activity_view(&messages);
        assert_eq!(view.omitted_calls, 0);
        assert_eq!(view.calls.len(), 1);
        assert_eq!(view.calls[0].tool_name, "edit");
        assert!(view.calls[0].is_error);
        assert_eq!(
            view.calls[0].result.as_deref(),
            Some("No matching hashline tag found.")
        );
        let rendered = view.render();
        assert!(rendered.contains("edit({\"path\":\"src/lib.rs\"})"));
        assert!(rendered.contains("error: No matching hashline tag found."));
        // The final assistant text is not part of the activity view.
        assert!(!rendered.contains("the build is fixed"));
    }

    #[test]
    fn pairing_follows_call_identity_not_transcript_position() {
        let messages = [
            assistant(vec![
                call("a", "read", serde_json::json!({"path": "one"})),
                call("b", "read", serde_json::json!({"path": "two"})),
            ]),
            result("b", "read", "second body", false),
            result("a", "read", "first body", true),
        ];
        let view = advisor_activity_view(&messages);
        assert_eq!(view.calls.len(), 2);
        assert_eq!(view.calls[0].result.as_deref(), Some("first body"));
        assert!(view.calls[0].is_error);
        assert_eq!(view.calls[1].result.as_deref(), Some("second body"));
        assert!(!view.calls[1].is_error);
        assert_eq!(view.calls[1].index, 2);
    }

    #[test]
    fn an_unanswered_call_borrows_no_later_result() {
        let messages = [
            assistant(vec![call(
                "a",
                "bash",
                serde_json::json!({"command": "cargo test"}),
            )]),
            result("b", "bash", "unrelated", false),
        ];
        let view = advisor_activity_view(&messages);
        assert_eq!(view.calls.len(), 1);
        assert_eq!(view.calls[0].result, None);
        assert!(view.render().contains("no result was recorded"));
    }

    #[test]
    fn long_bodies_are_cut_on_char_boundaries_and_marked() {
        let arguments = "é".repeat(ADVISOR_ACTIVITY_MAX_ARG_BYTES);
        let body = "x".repeat(ADVISOR_ACTIVITY_MAX_RESULT_BYTES * 2);
        let messages = [
            assistant(vec![call("a", "bash", Value::String(arguments))]),
            result("a", "bash", &body, false),
        ];
        let view = advisor_activity_view(&messages);
        let arg = &view.calls[0].arguments;
        assert!(arg.ends_with(TRUNCATED_MARKER));
        assert!(arg.trim_end_matches(TRUNCATED_MARKER).len() < ADVISOR_ACTIVITY_MAX_ARG_BYTES);
        let res = view.calls[0].result.as_deref().expect("result");
        assert!(res.ends_with(TRUNCATED_MARKER));
        assert_eq!(
            res.len(),
            ADVISOR_ACTIVITY_MAX_RESULT_BYTES + TRUNCATED_MARKER.len()
        );
    }

    #[test]
    fn many_calls_keep_the_most_recent_under_a_fixed_ceiling() {
        let mut messages = Vec::new();
        for i in 0..(ADVISOR_ACTIVITY_MAX_CALLS * 2) {
            let id = i.to_string();
            messages.push(assistant(vec![call(
                &id,
                "read",
                serde_json::json!({"n": i}),
            )]));
            messages.push(result(&id, "read", "body", false));
        }
        let view = advisor_activity_view(&messages);
        assert_eq!(view.calls.len(), ADVISOR_ACTIVITY_MAX_CALLS);
        assert_eq!(view.omitted_calls, ADVISOR_ACTIVITY_MAX_CALLS);
        // The newest call survives; its original turn-order index is kept.
        assert_eq!(
            view.calls.last().map(|call| call.index),
            Some(ADVISOR_ACTIVITY_MAX_CALLS * 2)
        );
        assert!(view.rendered_len() <= ADVISOR_ACTIVITY_MAX_VIEW_BYTES);
        assert!(view.render().contains("earlier call(s) omitted"));
    }

    #[test]
    fn oversized_results_shrink_the_view_to_the_byte_ceiling() {
        let mut messages = Vec::new();
        for i in 0..40 {
            let id = i.to_string();
            messages.push(assistant(vec![call(
                &id,
                "bash",
                serde_json::json!({"n": i}),
            )]));
            messages.push(result(
                &id,
                "bash",
                &"y".repeat(ADVISOR_ACTIVITY_MAX_RESULT_BYTES),
                false,
            ));
        }
        let view = advisor_activity_view(&messages);
        assert!(view.rendered_len() <= ADVISOR_ACTIVITY_MAX_VIEW_BYTES);
        assert!(view.omitted_calls > 0);
        // Truncation drops from the front: the final call is always retained.
        let last = view.calls.last().expect("at least one call survives");
        assert_eq!(last.index, 40);
    }

    #[test]
    fn only_tool_calls_become_rows_and_only_the_first_result_pairs() {
        let messages = [
            Message::user_text("prompt"),
            assistant(vec![Content::text("no tools here")]),
            assistant(vec![Content::Thinking {
                thinking: "considering".into(),
                thinking_signature: None,
            }]),
            result("orphan", "read", "no call to answer", false),
            assistant(vec![call("a", "read", Value::Null)]),
            result("a", "read", "first", false),
            result("a", "read", "duplicate", false),
        ];
        let view = advisor_activity_view(&messages);
        assert_eq!(
            view.calls.len(),
            1,
            "text, thinking and orphans add no rows"
        );
        assert_eq!(view.calls[0].arguments, "null");
        assert_eq!(view.calls[0].result.as_deref(), Some("first"));
    }

    #[test]
    fn image_only_results_render_as_an_omission_marker() {
        let messages = [
            assistant(vec![call("a", "read", Value::Null)]),
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "a".into(),
                tool_name: "read".into(),
                content: vec![Content::Image {
                    data: "AAAA".into(),
                    mime_type: "image/png".into(),
                }],
                is_error: false,
                timestamp: 0,
            }),
        ];
        let view = advisor_activity_view(&messages);
        assert_eq!(view.calls[0].result.as_deref(), Some(OMITTED_MARKER));
        assert!(!view.render().contains("AAAA"), "image bytes never render");
    }

    #[test]
    fn a_refused_call_is_marked_from_the_runtimes_synthetic_result() {
        let messages = [
            assistant(vec![call(
                "a",
                "bash",
                serde_json::json!({"command": "rm -rf build"}),
            )]),
            result("a", "bash", "permission denied: not on the allowlist", true),
            // An ordinary tool error is NOT a denial, even a loud one.
            assistant(vec![call(
                "b",
                "bash",
                serde_json::json!({"command": "ls"}),
            )]),
            result("b", "bash", "exit code 2", true),
            // A non-error that merely mentions the phrase is not a denial.
            assistant(vec![call("c", "read", Value::Null)]),
            result("c", "read", "permission denied: docs/notes.md", false),
        ];
        let view = advisor_activity_view(&messages);
        assert!(view.calls[0].permission_denied);
        assert!(view.calls[0].is_error);
        assert!(!view.calls[1].permission_denied);
        assert!(view.calls[1].is_error);
        assert!(!view.calls[2].permission_denied);
        let rendered = view.render();
        assert!(rendered.contains("permission denied; the call did not run"));
        assert!(
            !rendered.contains("not on the allowlist"),
            "refusal detail is not re-sent"
        );
    }

    #[test]
    fn an_ordinary_error_result_is_rendered_as_an_error() {
        let messages = [
            assistant(vec![call("a", "bash", Value::Null)]),
            result("a", "bash", "No matching hashline tag found.", true),
        ];
        assert!(advisor_activity_view(&messages)
            .render()
            .contains("error: "));
    }

    #[test]
    fn an_empty_turn_renders_nothing() {
        let view = advisor_activity_view(&[Message::user_text("just talk")]);
        assert!(view.calls.is_empty());
        assert_eq!(view.render(), "");
    }

    #[test]
    fn extending_with_a_continuation_keeps_turn_order_and_the_bounds() {
        let first = advisor_activity_view(&[
            assistant(vec![call("a", "read", serde_json::json!({"n": 1}))]),
            result("a", "read", "first body", false),
        ]);
        let continuation = advisor_activity_view(&[
            assistant(vec![call("b", "bash", serde_json::json!({"n": 2}))]),
            result("b", "bash", "exit code 1", true),
        ]);
        let mut combined = first.clone();
        combined.extend(continuation.clone());
        assert_eq!(combined.omitted_calls, 0);
        assert_eq!(combined.calls.len(), 2);
        // The continuation's call is numbered after the main turn's, even
        // though each view started its own numbering at 1.
        assert_eq!(combined.calls[0].index, 1);
        assert_eq!(combined.calls[1].index, 2);
        assert!(combined.calls[1].is_error);
        // The combined view is the two rounds rendered back to back, with
        // the continuation's calls numbered after the first round's.
        let mut renumbered = continuation.clone();
        for call in &mut renumbered.calls {
            call.index += first.calls.len() + first.omitted_calls;
        }
        let mut expected = first.render();
        expected.push_str(&renumbered.render());
        assert_eq!(combined.render(), expected);

        // Every bound is re-applied to the combination: past the call ceiling
        // the oldest calls are omitted and counted, newest kept.
        let mut many = AdvisorActivityView::default();
        for _ in 0..4 {
            many.extend(advisor_activity_view(&[assistant(vec![call(
                "a",
                "read",
                Value::Null,
            )])]));
            many.extend(advisor_activity_view(&[assistant(vec![call(
                "b",
                "read",
                Value::Null,
            )])]));
        }
        assert_eq!(many.calls.len(), 8);
        for _ in 0..ADVISOR_ACTIVITY_MAX_CALLS {
            many.extend(advisor_activity_view(&[assistant(vec![call(
                "c",
                "read",
                Value::Null,
            )])]));
        }
        assert_eq!(many.calls.len(), ADVISOR_ACTIVITY_MAX_CALLS);
        assert_eq!(many.omitted_calls, 8);
        assert_eq!(
            many.calls.last().map(|call| call.index),
            Some(ADVISOR_ACTIVITY_MAX_CALLS + 8)
        );
        assert!(many.rendered_len() <= ADVISOR_ACTIVITY_MAX_VIEW_BYTES);
    }

    #[test]
    fn text_of_handles_empty_and_mixed_content_blocks() {
        assert_eq!(text_of(&[]), "");

        let blocks = vec![
            Content::text("hello "),
            Content::Thinking {
                thinking: "private reasoning".into(),
                thinking_signature: Some("sig".into()),
            },
            Content::Image {
                data: "aGVsbG8=".into(),
                mime_type: "image/png".into(),
            },
            call("call-1", "read", serde_json::json!({ "path": "a.rs" })),
            Content::text(" world"),
        ];
        assert_eq!(text_of(&blocks), format!("hello {OMITTED_MARKER} world"));

        let only_non_text = vec![
            Content::Thinking {
                thinking: "ignored".into(),
                thinking_signature: None,
            },
            call("call-2", "bash", Value::Null),
        ];
        assert_eq!(text_of(&only_non_text), "");
    }
}
