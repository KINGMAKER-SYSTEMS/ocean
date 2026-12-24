//! Provider-context branching inspired by Oh My Pi's MIT-licensed checkpoint
//! and branch summary mechanism. See the workspace NOTICE for provenance.

use ocean_protocol::{AssistantMessage, Content, Message, StopReason, Tool, ToolResultMessage};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

pub const CHECKPOINT: &str = "checkpoint";
pub const REWIND: &str = "rewind";
const MAX_REPORT_BYTES: usize = 8_192;
const REWIND_NOTICE: &str = "Context rewound. Filesystem and other tool effects remain in effect.";

pub(crate) fn definitions() -> [Tool; 2] {
    [
        Tool {
            name: CHECKPOINT.into(),
            description: "Mark the context before exploring and return a checkpoint ID for this turn. Call alone. Only one checkpoint can be open.".into(),
            parameters: json!({"type": "object", "properties": {"goal": {"type": "string"}}, "required": ["goal"], "additionalProperties": false}),
        },
        Tool {
            name: REWIND.into(),
            description: "Replace exploration since the checkpoint with a concise report in model context. Include findings and any tool effects that already happened. Use the current checkpoint ID and call alone. Tool effects remain in effect.".into(),
            parameters: json!({"type": "object", "properties": {"checkpoint_id": {"type": "string"}, "report": {"type": "string"}}, "required": ["checkpoint_id", "report"], "additionalProperties": false}),
        },
    ]
}

/// A completed rewind in the append-only session transcript. Both ordinals
/// refer to assistant messages starting singleton, successful tool batches.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ContextRewind {
    checkpoint: usize,
    rewind: usize,
    id: Uuid,
}

/// Context changes are committed alongside their complete tool round.
#[derive(Clone, Debug)]
pub enum ContextChange {
    Marked,
    Rewound(ContextRewind),
}

/// Additive provider context state stored alongside the original session rows.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ContextHistory {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    rewinds: Vec<ContextRewind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compaction: Option<Compaction>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Compaction {
    // Count in the rewind-projected history, before inserting the summary.
    elided: usize,
    summary: Message,
}

#[derive(Default)]
pub(crate) struct ProjectedHistory {
    pub(crate) messages: Vec<Message>,
    pub(crate) latest_operator_input: Option<usize>,
}

impl ProjectedHistory {
    fn extend_original(&mut self, messages: impl Iterator<Item = Message>) {
        for message in messages {
            if matches!(message, Message::User { .. }) && !message.is_runtime_note() {
                self.latest_operator_input = Some(self.messages.len());
            }
            self.messages.push(message);
        }
    }
}

impl ContextHistory {
    pub(crate) fn has_projection(&self) -> bool {
        self.compaction.is_some() || !self.rewinds.is_empty()
    }

    pub fn record_rewind(&mut self, rewind: ContextRewind) {
        self.rewinds.push(rewind);
    }

    /// Replace the visible prefix with a summary. New rewinds can only cover
    /// rows appended by later turns, so the existing prefix count stays valid.
    pub fn compact(&mut self, visible_prefix: usize, summary: Message) {
        if visible_prefix == 0 {
            return;
        }
        let elided = match &self.compaction {
            Some(previous) => previous.elided.saturating_add(visible_prefix - 1),
            None => visible_prefix,
        };
        self.compaction = Some(Compaction { elided, summary });
    }

    /// Whether a summary stands for the first rows of the projected history.
    pub fn is_compacted(&self) -> bool {
        self.compaction.is_some()
    }

    pub fn project(&self, messages: &[Message]) -> Vec<Message> {
        self.project_with(messages, |index| messages[index].clone())
            .messages
    }

    pub(crate) fn project_with(
        &self,
        messages: &[Message],
        copy: impl FnMut(usize) -> Message,
    ) -> ProjectedHistory {
        let mut projected = project_rewinds(messages, &self.rewinds, copy);
        if let Some(compaction) = &self.compaction {
            if compaction.elided <= projected.messages.len()
                && !matches!(
                    projected.messages.get(compaction.elided),
                    Some(Message::ToolResult(_))
                )
            {
                projected
                    .messages
                    .splice(..compaction.elided, [compaction.summary.clone()]);
                projected.latest_operator_input = projected
                    .latest_operator_input
                    .and_then(|index| index.checked_sub(compaction.elided))
                    .map(|index| index + 1);
            }
        }
        projected
    }
}

#[derive(Default)]
pub(crate) struct OpenCheckpoint(Option<(Uuid, usize)>);

impl OpenCheckpoint {
    pub(crate) fn execute(
        &mut self,
        name: &str,
        args: &Value,
        messages: &[Message],
    ) -> Result<(String, ContextChange), &'static str> {
        // The loop calls this only with the singleton assistant call appended,
        // after permission and before appending its result.
        let boundary = messages.len() - 1;
        if name == CHECKPOINT {
            if self.0.is_some() {
                return Err("a checkpoint is already open in this turn");
            }
            if args["goal"]
                .as_str()
                .is_none_or(|goal| goal.trim().is_empty())
            {
                return Err("checkpoint requires a goal");
            }
            let id = Uuid::new_v4();
            self.0 = Some((id, boundary));
            return Ok((id.to_string(), ContextChange::Marked));
        }

        let (id, checkpoint) = self
            .0
            .ok_or("stale checkpoint: no open checkpoint in this turn")?;
        if checkpoint_id(args) != Some(id) {
            return Err("stale checkpoint: ID does not match the open checkpoint");
        }
        if report(args).is_none() {
            return Err("rewind requires a non-empty report of at most 8192 bytes");
        }
        if !valid_checkpoint(messages, checkpoint, id)
            || !complete_batches(&messages[checkpoint..boundary])
        {
            return Err("stale checkpoint: transcript boundary is invalid");
        }
        self.0 = None;
        Ok((
            REWIND_NOTICE.into(),
            ContextChange::Rewound(ContextRewind {
                checkpoint,
                rewind: boundary,
                id,
            }),
        ))
    }
}

fn checkpoint_id(args: &Value) -> Option<Uuid> {
    Uuid::parse_str(args["checkpoint_id"].as_str()?).ok()
}

fn report(args: &Value) -> Option<&str> {
    let text = args["report"].as_str()?.trim();
    (!text.is_empty() && text.len() <= MAX_REPORT_BYTES).then_some(text)
}

fn valid_checkpoint(messages: &[Message], index: usize, id: Uuid) -> bool {
    singleton_result(messages, index, CHECKPOINT)
        .and_then(|(_, _, result)| Uuid::parse_str(result.content.first()?.as_text()?).ok())
        == Some(id)
}

fn singleton_result<'a>(
    messages: &'a [Message],
    index: usize,
    tool: &str,
) -> Option<(&'a AssistantMessage, &'a Value, &'a ToolResultMessage)> {
    let [Message::Assistant(assistant), Message::ToolResult(result), ..] = messages.get(index..)?
    else {
        return None;
    };
    let mut calls = tool_calls(assistant);
    let (id, name, args) = calls.next()?;
    (assistant.stop_reason == StopReason::ToolUse
        && calls.next().is_none()
        && name == tool
        && paired(result, id, name)
        && !result.is_error
        && !matches!(messages.get(index + 2), Some(Message::ToolResult(_))))
    .then_some((assistant, args, result))
}

fn tool_calls(assistant: &AssistantMessage) -> impl Iterator<Item = (&str, &str, &Value)> {
    assistant
        .content
        .iter()
        .filter_map(|content| match content {
            Content::ToolCall {
                id,
                name,
                arguments,
                ..
            } => Some((id.as_str(), name.as_str(), arguments)),
            _ => None,
        })
}

fn paired(result: &ToolResultMessage, id: &str, name: &str) -> bool {
    result.tool_call_id == id && result.tool_name == name
}

fn complete_batches(messages: &[Message]) -> bool {
    let mut rows = messages.iter();
    while let Some(message) = rows.next() {
        match message {
            Message::User { .. } => {}
            Message::Assistant(assistant) => {
                for (id, name, _) in tool_calls(assistant) {
                    if !matches!(rows.next(), Some(Message::ToolResult(result)) if paired(result, id, name))
                    {
                        return false;
                    }
                }
            }
            Message::ToolResult(_) => return false,
        }
    }
    true
}

/// Retain everything outside completed rewinds and every user row inside them:
/// operator input, delivered steers and runtime notes. Invalid or overlapping
/// records hide nothing.
fn project_rewinds(
    messages: &[Message],
    rewinds: &[ContextRewind],
    mut copy: impl FnMut(usize) -> Message,
) -> ProjectedHistory {
    let mut projected = ProjectedHistory::default();
    let mut cursor = 0;
    for rewind in rewinds {
        if rewind.checkpoint < cursor
            || rewind.checkpoint >= rewind.rewind
            || !valid_checkpoint(messages, rewind.checkpoint, rewind.id)
        {
            continue;
        }
        let Some((assistant, args, result)) = singleton_result(messages, rewind.rewind, REWIND)
        else {
            continue;
        };
        if result.content.first().and_then(Content::as_text) != Some(REWIND_NOTICE) {
            continue;
        }
        let Some(text) = report(args).filter(|_| checkpoint_id(args) == Some(rewind.id)) else {
            continue;
        };
        let end = rewind.rewind + 2;
        if !complete_batches(&messages[rewind.checkpoint..end]) {
            continue;
        }
        projected.extend_original((cursor..rewind.checkpoint).map(&mut copy));
        projected.extend_original(
            (rewind.checkpoint..end)
                .filter(|&index| matches!(messages[index], Message::User { .. }))
                .map(&mut copy),
        );
        // Some providers interpret a final assistant message as prefill. Use
        // a labeled context input and keep its true provenance in the raw rows.
        projected.messages.push(Message::User {
            content: vec![Content::text(format!(
                "[Ocean checkpoint report generated by the assistant] {REWIND_NOTICE}\n{text}"
            ))],
            timestamp: assistant.timestamp,
        });
        cursor = end;
    }
    projected.extend_original((cursor..messages.len()).map(copy));
    projected
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(name: &str, arguments: Value) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![Content::ToolCall {
                id: "call_1".into(),
                name: name.into(),
                arguments,
                thought_signature: None,
            }],
            api: "test".into(),
            provider: "test".into(),
            model: "test".into(),
            usage: Default::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: 0,
        })
    }

    fn result(tool_name: &str, text: &str) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: "call_1".into(),
            tool_name: tool_name.into(),
            content: vec![Content::text(text)],
            is_error: false,
            timestamp: 0,
        })
    }

    fn assistant_text(text: &str) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![Content::text(text)],
            api: "test".into(),
            provider: "test".into(),
            model: "test".into(),
            usage: Default::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 0,
        })
    }

    #[test]
    fn empty_prefix_leaves_history_unprojected() {
        let mut history = ContextHistory::default();
        let rows = [Message::user_text("question"), assistant_text("answer")];
        assert!(!history.has_projection());
        assert_eq!(json!(history.project(&rows)), json!(rows));

        history.compact(0, Message::user_text("unused summary"));
        assert!(!history.has_projection());
        assert_eq!(json!(history.project(&rows)), json!(rows));
    }

    #[test]
    fn repeated_compaction_counts_the_previous_summary_as_one_visible_row() {
        let mut history = ContextHistory::default();
        let mut rows = vec![
            Message::user_text("first question"),
            assistant_text("first answer"),
            Message::user_text("second question"),
            assistant_text("second answer"),
        ];
        let summary = Message::user_text("first summary");
        history.compact(2, summary.clone());
        assert!(history.has_projection());
        assert_eq!(
            json!(history.project(&rows)),
            json!([summary, rows[2], rows[3]])
        );

        rows.push(Message::user_text("third question"));
        let updated = Message::user_text("second summary");
        history.compact(2, updated.clone());
        assert_eq!(
            json!(history.project(&rows)),
            json!([updated, rows[3], rows[4]])
        );
    }

    #[test]
    fn projection_skips_compaction_that_would_orphan_a_tool_result() {
        let mut history = ContextHistory::default();
        let rows = [
            Message::user_text("read the file"),
            request("read", json!({})),
            result("read", "contents"),
            assistant_text("done"),
        ];
        history.compact(2, Message::user_text("summary"));
        assert_eq!(json!(history.project(&rows)), json!(rows));
    }

    #[test]
    fn a_runtime_note_is_sent_but_is_not_operator_input() {
        let rows = [
            Message::user_text("read the file"),
            request("read", json!({})),
            result("read", "contents"),
            Message::runtime_note("3 more rounds."),
        ];
        let projected = ContextHistory::default().project_with(&rows, |index| rows[index].clone());
        assert_eq!(json!(projected.messages), json!(rows));
        assert_eq!(projected.latest_operator_input, Some(0));
    }

    #[test]
    fn checkpoint_refuses_partial_batches_and_consumes_only_the_matching_id() {
        let mut open = OpenCheckpoint::default();
        let mut rows = vec![request(CHECKPOINT, json!({"goal": "explore"}))];
        let (id, _) = open
            .execute(CHECKPOINT, &json!({"goal": "explore"}), &rows)
            .unwrap();
        rows.push(result(CHECKPOINT, &id));
        rows.push(request("write", json!({})));
        let args = json!({"checkpoint_id": id, "report": "wrote once"});
        rows.push(request(REWIND, args.clone()));
        assert_eq!(
            open.execute(REWIND, &args, &rows).unwrap_err(),
            "stale checkpoint: transcript boundary is invalid"
        );

        rows.insert(3, result("write", "done"));
        rows.insert(4, Message::user_text("operator steer"));
        let (text, rewind) = open.execute(REWIND, &args, &rows).unwrap();
        let ContextChange::Rewound(rewind) = rewind else {
            panic!("successful rewind must record the completed range");
        };
        rows.push(result(REWIND, &text));
        assert!(open.execute(REWIND, &args, &rows).is_err());
        assert!(OpenCheckpoint::default()
            .execute(REWIND, &args, &rows)
            .is_err());

        let mut context = ContextHistory::default();
        context.record_rewind(rewind);
        let projected = context.project_with(&rows, |index| rows[index].clone());
        assert_eq!(projected.messages.len(), 2);
        assert_eq!(
            projected.latest_operator_input,
            Some(0),
            "the report has a provider user role but is not operator input"
        );
        rows.remove(3);
        assert_eq!(
            serde_json::to_vec(&context.project(&rows)).unwrap(),
            serde_json::to_vec(&rows).unwrap()
        );
    }

    fn result_for(id: &str, tool_name: &str) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: tool_name.into(),
            content: vec![Content::text("ok")],
            is_error: false,
            timestamp: 0,
        })
    }

    fn two_calls() -> Message {
        let Message::Assistant(mut assistant) = request("first", json!({})) else {
            unreachable!();
        };
        assistant.content.push(Content::ToolCall {
            id: "call_2".into(),
            name: "second".into(),
            arguments: json!({}),
            thought_signature: None,
        });
        Message::Assistant(assistant)
    }

    #[test]
    fn checkpoint_id_accepts_only_a_uuid_string() {
        let id = Uuid::new_v4();
        assert_eq!(
            checkpoint_id(&json!({"checkpoint_id": id.to_string()})),
            Some(id)
        );
        assert_eq!(checkpoint_id(&json!({})), None);
        assert_eq!(checkpoint_id(&json!({"checkpoint_id": 7})), None);
        assert_eq!(checkpoint_id(&json!({"checkpoint_id": "not-a-uuid"})), None);
    }

    #[test]
    fn report_trims_and_enforces_the_byte_cap() {
        assert_eq!(report(&json!({"report": "  hi  "})), Some("hi"));
        assert_eq!(report(&json!({"report": ""})), None);
        assert_eq!(report(&json!({"report": "   "})), None);
        let at_cap = "a".repeat(MAX_REPORT_BYTES);
        assert_eq!(report(&json!({"report": at_cap})), Some(at_cap.as_str()));
        let over = "a".repeat(MAX_REPORT_BYTES + 1);
        assert_eq!(report(&json!({"report": over})), None);
        assert_eq!(report(&json!({"report": 5})), None);
        assert_eq!(report(&json!({})), None);
    }

    #[test]
    fn complete_batches_requires_each_call_to_be_followed_by_its_result() {
        assert!(complete_batches(&[]));
        assert!(complete_batches(&[Message::user_text("hi")]));
        assert!(complete_batches(&[
            Message::user_text("hi"),
            request("write", json!({})),
            result("write", "done"),
        ]));

        assert!(!complete_batches(&[
            request("write", json!({})),
            result_for("call_other", "write"),
        ]));
        assert!(!complete_batches(&[
            request("write", json!({})),
            result("read", "done"),
        ]));
        assert!(!complete_batches(&[request("write", json!({}))]));
        assert!(!complete_batches(&[
            request("write", json!({})),
            Message::user_text("steer"),
        ]));
        assert!(!complete_batches(&[result("write", "stray")]));
        assert!(!complete_batches(&[
            Message::user_text("hi"),
            result("write", "stray"),
        ]));
    }

    #[test]
    fn complete_batches_needs_every_parallel_result_in_order() {
        assert!(complete_batches(&[
            two_calls(),
            result_for("call_1", "first"),
            result_for("call_2", "second"),
        ]));
        assert!(!complete_batches(&[
            two_calls(),
            result_for("call_2", "second"),
            result_for("call_1", "first"),
        ]));
        assert!(!complete_batches(&[
            two_calls(),
            result_for("call_1", "first"),
        ]));
    }

    #[test]
    fn tool_calls_yields_only_tool_call_blocks_in_order() {
        let Message::Assistant(mut assistant) = request("read", json!({"a": 1})) else {
            unreachable!();
        };
        assistant.content.clear();
        assert_eq!(tool_calls(&assistant).count(), 0);

        let args_a = json!({"a": 1});
        let args_b = json!({"b": 2});
        assistant.content = vec![
            Content::text("thinking"),
            Content::ToolCall {
                id: "c1".into(),
                name: "read".into(),
                arguments: args_a.clone(),
                thought_signature: None,
            },
            Content::text("more"),
            Content::ToolCall {
                id: "c2".into(),
                name: "write".into(),
                arguments: args_b.clone(),
                thought_signature: None,
            },
        ];
        assert_eq!(
            tool_calls(&assistant).collect::<Vec<_>>(),
            vec![("c1", "read", &args_a), ("c2", "write", &args_b)]
        );
    }

    #[test]
    fn singleton_result_validates_tool_pairing_stop_reason_and_boundaries() {
        let args = json!({"goal": "check"});
        let valid = vec![
            Message::user_text("start"),
            request(CHECKPOINT, args.clone()),
            result(CHECKPOINT, "ok"),
            Message::user_text("after"),
        ];
        let (assistant, matched_args, res) =
            singleton_result(&valid, 1, CHECKPOINT).expect("valid singleton");
        assert_eq!(assistant.stop_reason, StopReason::ToolUse);
        assert_eq!(matched_args, &args);
        assert_eq!(res.tool_name, CHECKPOINT);

        assert!(singleton_result(&valid, 0, CHECKPOINT).is_none());
        assert!(singleton_result(&valid, 3, CHECKPOINT).is_none());
        assert!(singleton_result(&valid, 99, CHECKPOINT).is_none());
        assert!(singleton_result(&valid, 1, REWIND).is_none());

        let mut wrong_stop = vec![request(CHECKPOINT, json!({})), result(CHECKPOINT, "ok")];
        if let Message::Assistant(a) = &mut wrong_stop[0] {
            a.stop_reason = StopReason::Stop;
        }
        let mut err_res = vec![request(CHECKPOINT, json!({})), result(CHECKPOINT, "boom")];
        if let Message::ToolResult(r) = &mut err_res[1] {
            r.is_error = true;
        }
        for (msgs, tool) in [
            (wrong_stop, CHECKPOINT),
            (vec![two_calls(), result_for("call_1", "first")], "first"),
            (
                vec![
                    request(CHECKPOINT, json!({})),
                    result_for("other", CHECKPOINT),
                ],
                CHECKPOINT,
            ),
            (
                vec![request(CHECKPOINT, json!({})), result(REWIND, "ok")],
                CHECKPOINT,
            ),
            (err_res, CHECKPOINT),
            (
                vec![
                    request(CHECKPOINT, json!({})),
                    result(CHECKPOINT, "ok"),
                    result_for("call_2", "extra"),
                ],
                CHECKPOINT,
            ),
        ] {
            assert!(singleton_result(&msgs, 0, tool).is_none());
        }
    }

    #[test]
    fn valid_checkpoint_requires_matching_uuid_in_singleton_checkpoint_result() {
        let id = Uuid::new_v4();
        let good = vec![
            request(CHECKPOINT, json!({"goal": "explore"})),
            result(CHECKPOINT, &id.to_string()),
        ];
        assert!(valid_checkpoint(&good, 0, id));
        assert!(!valid_checkpoint(&good, 0, Uuid::new_v4()));
        assert!(!valid_checkpoint(&good, 1, id));

        let mut empty = result(CHECKPOINT, "");
        if let Message::ToolResult(r) = &mut empty {
            r.content.clear();
        }
        for bad in [
            vec![
                request(CHECKPOINT, json!({})),
                result(CHECKPOINT, "not-a-uuid"),
            ],
            vec![request(CHECKPOINT, json!({})), empty],
            vec![request(REWIND, json!({})), result(REWIND, &id.to_string())],
        ] {
            assert!(!valid_checkpoint(&bad, 0, id));
        }
    }
}
