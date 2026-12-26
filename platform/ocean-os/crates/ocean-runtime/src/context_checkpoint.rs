//! Provider-context branching inspired by Oh My Pi's MIT-licensed checkpoint
//! and branch summary mechanism. See the workspace NOTICE for provenance.

use crate::agent_loop::{cut_text, estimate_tokens_json, image_tokens};
use ocean_agent_sdk::turn_notes;
use ocean_protocol::{
    now_ms, AssistantMessage, Content, Message, StopReason, Tool, ToolResultMessage,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

mod budget;
pub use budget::{context_budget, HideStep};

pub const CHECKPOINT: &str = "checkpoint";
pub const REWIND: &str = "rewind";
const MAX_REPORT_BYTES: usize = 8_192;
/// The most that a summary repeats of the request it hides, in estimated tokens.
const MAX_REQUEST_TOKENS: usize = 25_000;
const SUMMARY_LABEL: &str = "\n\nSummary:\n";
const NEXT_REQUEST_LABEL: &str = "\n\nThen, word for word:\n";
/// The user row that earlier versions put, with a summary, in the place of the
/// messages that a compaction deleted.
pub const COMPACTED_NOTICE: &str = "The session was compacted. Below is a summary of the \
                                    conversation that was replaced to save context.";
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
    // How many rows the session had saved by then.
    #[serde(default)]
    rows: usize,
    summary: Message,
}

impl ContextHistory {
    /// The saved row before which the latest summary was made, and how many
    /// messages it stands for. `None` also for one that an earlier version made.
    pub fn compacted_at(&self) -> Option<(usize, usize)> {
        let compaction = self.compaction.as_ref().filter(|it| it.rows > 0)?;
        Some((compaction.rows, compaction.elided))
    }
}

/// What the model reads of a session's saved rows.
#[derive(Default)]
pub struct ProjectedHistory {
    pub messages: Vec<Message>,
    /// The saved row of each message. A summary and a rewind report have none.
    rows: Vec<Option<usize>>,
    /// The first message is a summary of rows that are not sent.
    pub summarized: bool,
}

impl ProjectedHistory {
    fn extend_original(
        &mut self,
        rows: impl Iterator<Item = usize>,
        copy: &mut impl FnMut(usize) -> Message,
    ) {
        for row in rows {
            self.messages.push(copy(row));
            self.rows.push(Some(row));
        }
    }

    /// The instruction that the current turn works on, unless the summary stands
    /// for it.
    pub(crate) fn latest_operator_input(&self) -> Option<usize> {
        self.messages
            .iter()
            .zip(&self.rows)
            .rposition(|(message, row)| row.is_some() && is_operator_input(message))
    }

    /// The latest thing that a person wrote, by `is_request`, if hiding the first
    /// `prefix` messages would hide it. See [`Self::requests_before`].
    pub fn hidden_request(
        &self,
        saved: &[Message],
        prefix: usize,
        context_window: u32,
        is_request: impl Fn(&Message) -> bool,
    ) -> Option<Message> {
        let mut kept = self.messages.iter().zip(&self.rows).skip(prefix);
        if kept.any(|(message, row)| row.is_some() && is_request(message)) {
            return None;
        }
        self.requests_before(saved, None, prefix, context_window as usize, is_request)
    }

    /// The last thing that a person wrote before message `prefix`, as one message.
    /// In a turn under way, whose own rows begin at `turn_start`, that is the
    /// request of the turn, the message that opened it and all that was sent into
    /// it. They are read from the `saved` rows, because an earlier summary may be
    /// all that is left of them here. What is large for `limit` tokens is
    /// shortened, so that the summary that repeats it still fits beside the work
    /// that follows.
    fn requests_before(
        &self,
        saved: &[Message],
        turn_start: Option<usize>,
        prefix: usize,
        limit: usize,
        is_request: impl Fn(&Message) -> bool,
    ) -> Option<Message> {
        let kept = self.rows[prefix..].iter().flatten().next();
        let saved = &saved[..kept.copied().unwrap_or(saved.len())];
        let before_turn = &saved[..turn_start.unwrap_or(saved.len()).min(saved.len())];
        let first = before_turn.iter().rposition(&is_request).unwrap_or(0);
        let mut last = None;
        let mut requests: Vec<Vec<Content>> = Vec::new();
        for (row, message) in saved.iter().enumerate().skip(first) {
            let Message::User { content, timestamp } = message else {
                continue;
            };
            if is_request(message) || Some(row + 1) == turn_start {
                last = Some(*timestamp);
                requests.push(content.iter().map(without_code).collect());
            }
        }
        let mut repeated = Vec::new();
        for content in shorten_requests(&requests, MAX_REQUEST_TOKENS.min(limit / 8)) {
            if !repeated.is_empty() {
                repeated.push(Content::text(NEXT_REQUEST_LABEL));
            }
            repeated.extend(content);
        }
        Some(Message::User {
            content: repeated,
            timestamp: last?,
        })
    }
}

/// A part of a request without the code that Ocean looked up for it. The files are
/// still there, and the room is for the words of the person.
fn without_code(part: &Content) -> Content {
    let text = part.as_text().unwrap_or_default();
    match turn_notes::find_looked_up_code(text) {
        Some(code) => Content::text(text.replacen(code, "", 1)),
        None => part.clone(),
    }
}

/// `requests` in at most about `room` tokens. Each has an equal share, and what
/// a short one leaves goes to the longer ones.
fn shorten_requests(requests: &[Vec<Content>], mut room: usize) -> Vec<Vec<Content>> {
    let cost = |part: &Content| match part {
        Content::Image { data, .. } => image_tokens(data.len(), true),
        _ => estimate_tokens_json(part),
    };
    let mut shortest_first: Vec<_> = (0..requests.len()).collect();
    shortest_first.sort_by_key(|&index| requests[index].iter().map(cost).sum::<usize>());
    let mut shortened = vec![Vec::new(); requests.len()];
    for (done, index) in shortest_first.into_iter().enumerate() {
        let mut share = room / (requests.len() - done);
        room -= share;
        let parts = requests[index].iter().map(|part| {
            let cost = cost(part);
            if cost <= share {
                share -= cost;
                return part.clone();
            }
            let Content::Text { text } = part else {
                return Content::text("[A picture in this request is not repeated here.]");
            };
            let mut text = text.clone();
            cut_text(&mut text, std::mem::take(&mut share) * 4, "request");
            Content::text(text)
        });
        shortened[index] = parts.collect();
        room += share;
    }
    shortened
}

fn is_operator_input(message: &Message) -> bool {
    matches!(message, Message::User { .. }) && !message.is_runtime_note()
}

/// The summary of a session that an earlier version compacted, which is all that
/// is left of the messages before it.
pub fn summary_of_deleted_rows(saved: &[Message]) -> Option<&str> {
    let [Message::User { content, .. }, Message::Assistant(summary), ..] = saved else {
        return None;
    };
    if content.first()?.as_text()? != COMPACTED_NOTICE {
        return None;
    }
    summary.content.iter().find_map(Content::as_text)
}

impl ContextHistory {
    pub(crate) fn has_projection(&self) -> bool {
        self.compaction.is_some() || !self.rewinds.is_empty()
    }

    pub fn record_rewind(&mut self, rewind: ContextRewind) {
        self.rewinds.push(rewind);
    }

    /// Let one user message stand for the visible prefix: `heading`, which is
    /// told how many messages are hidden in all, then `request` word for word,
    /// then `summary`, if any. The `saved_rows` stay. New rewinds can only cover
    /// rows appended by later turns, so the existing prefix count stays valid.
    pub fn compact(
        &mut self,
        saved_rows: usize,
        visible_prefix: usize,
        heading: impl FnOnce(usize) -> String,
        request: Option<Message>,
        summary: &str,
    ) {
        if visible_prefix == 0 {
            return;
        }
        let elided = match &self.compaction {
            Some(previous) => previous.elided.saturating_add(visible_prefix - 1),
            None => visible_prefix,
        };
        let mut text = heading(elided);
        let mut content = Vec::new();
        if let Some(Message::User { content: asked, .. }) = request {
            text.push_str("\n\nLatest request, word for word:\n");
            content = asked;
        }
        content.insert(0, Content::text(text));
        if !summary.is_empty() {
            content.push(Content::text(format!("{SUMMARY_LABEL}{summary}")));
        }
        self.compaction = Some(Compaction {
            elided,
            rows: saved_rows,
            summary: Message::User {
                content,
                timestamp: now_ms(),
            },
        });
    }

    /// What a model wrote about the messages that are hidden now.
    pub fn summary_text(&self) -> Option<&str> {
        match &self.compaction.as_ref()?.summary {
            Message::User { content, .. } => content.last()?.as_text()?.strip_prefix(SUMMARY_LABEL),
            // Earlier versions stored the summary as an answer.
            Message::Assistant(answer) => answer.content.first()?.as_text(),
            Message::ToolResult(_) => None,
        }
    }

    pub fn project(&self, messages: &[Message]) -> Vec<Message> {
        self.project_with(messages, |index| messages[index].clone())
            .messages
    }

    pub fn project_with(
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
                projected.rows.splice(..compaction.elided, [None]);
                projected.summarized = true;
            }
        }
        projected
    }
}

#[derive(Default)]
pub(crate) struct OpenCheckpoint(Option<(Uuid, usize)>);

impl OpenCheckpoint {
    /// The checkpoint that the rows from `first` on have left open. One that is
    /// hidden is not: the model does not see its id, so it could never close it.
    pub(crate) fn left_open(messages: &[Message], first: usize, history: &ContextHistory) -> Self {
        let last = (first..messages.len()).rev().find_map(|index| {
            if singleton_result(messages, index, REWIND).is_some() {
                return Some(None);
            }
            Some(Some((marked_id(messages, index)?, index)))
        });
        Self(last.flatten().filter(|(_, row)| {
            let sent = history.project_with(messages, |index| messages[index].clone());
            sent.rows.contains(&Some(*row))
        }))
    }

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
    marked_id(messages, index) == Some(id)
}

/// The ID of the checkpoint that was set at `index`.
fn marked_id(messages: &[Message], index: usize) -> Option<Uuid> {
    let (_, _, result) = singleton_result(messages, index, CHECKPOINT)?;
    Uuid::parse_str(result.content.first()?.as_text()?).ok()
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
        projected.extend_original(cursor..rewind.checkpoint, &mut copy);
        projected.extend_original(
            (rewind.checkpoint..end)
                .filter(|&index| matches!(messages[index], Message::User { .. })),
            &mut copy,
        );
        // Some providers interpret a final assistant message as prefill. Use
        // a labeled context input and keep its true provenance in the raw rows.
        projected.messages.push(Message::User {
            content: vec![Content::text(format!(
                "[Ocean checkpoint report generated by the assistant] {REWIND_NOTICE}\n{text}"
            ))],
            timestamp: assistant.timestamp,
        });
        projected.rows.push(None);
        cursor = end;
    }
    projected.extend_original(cursor..messages.len(), &mut copy);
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
            native_run: None,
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
            native_run: None,
            timestamp: 0,
        })
    }

    /// Hides `prefix` visible rows behind `text` and returns the summary row.
    fn summarize(history: &mut ContextHistory, prefix: usize, text: &str) -> Message {
        history.compact(0, prefix, |hidden| format!("[{hidden} hidden]"), None, text);
        history.compaction.as_ref().unwrap().summary.clone()
    }

    #[test]
    fn empty_prefix_leaves_history_unprojected() {
        let mut history = ContextHistory::default();
        let rows = [Message::user_text("question"), assistant_text("answer")];
        assert!(!history.has_projection());
        assert_eq!(json!(history.project(&rows)), json!(rows));

        history.compact(0, 0, |_| "unused".into(), None, "summary");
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
        let summary = summarize(&mut history, 2, "first summary");
        assert!(history.has_projection());
        assert_eq!(
            json!(history.project(&rows)),
            json!([summary, rows[2], rows[3]])
        );

        rows.push(Message::user_text("third question"));
        let updated = summarize(&mut history, 2, "second summary");
        assert!(json!(updated).to_string().contains("[3 hidden]"));
        assert_eq!(
            json!(history.project(&rows)),
            json!([updated, rows[3], rows[4]])
        );
    }

    #[test]
    fn a_checkpoint_that_is_hidden_is_not_open_any_more() {
        let id = Uuid::new_v4();
        let mut rows = vec![
            Message::user_text("look around"),
            request(CHECKPOINT, json!({ "goal": "look" })),
            result(CHECKPOINT, &id.to_string()),
            assistant_text("looked"),
        ];
        let mut history = ContextHistory::default();
        let open = OpenCheckpoint::left_open(&rows, 0, &history);
        assert_eq!(open.0, Some((id, 1)));

        summarize(&mut history, 3, "");
        let mut open = OpenCheckpoint::left_open(&rows, 0, &history);
        rows.push(request(CHECKPOINT, json!({ "goal": "again" })));
        assert!(open
            .execute(CHECKPOINT, &json!({ "goal": "again" }), &rows)
            .is_ok());
    }

    #[test]
    fn a_summary_repeats_the_request_it_hides_from_the_saved_rows() {
        let picture = Content::Image {
            data: "AAAA".into(),
            mime_type: "image/png".into(),
        };
        let request_row = Message::User {
            content: vec![Content::text("  fix \"it\"\n\nnow "), picture],
            timestamp: 7,
        };
        let mut rows = vec![
            Message::user_text("older question"),
            assistant_text("answer"),
            request_row.clone(),
            request("read", json!({})),
            result("read", "contents"),
            Message::runtime_note("3 more rounds."),
            assistant_text("read it"),
        ];
        let mut history = ContextHistory::default();
        // The second time only the first summary is left of the request.
        for (prefix, hidden) in [(3, 3), (3, 5)] {
            let view = history.project_with(&rows, |index| rows[index].clone());
            let repeated = view
                .hidden_request(&rows, prefix, 200_000, is_operator_input)
                .unwrap();
            assert_eq!(json!(repeated), json!(request_row));
            history.compact(
                rows.len(),
                prefix,
                |hidden| format!("[{hidden}]"),
                Some(repeated),
                "all of it",
            );
            let view = history.project_with(&rows, |index| rows[index].clone());
            assert!(view.summarized);
            assert_eq!(view.latest_operator_input(), None);
            let Message::User { content, .. } = &view.messages[0] else {
                panic!("a summary is sent as a user message");
            };
            let Message::User { content: sent, .. } = &request_row else {
                unreachable!()
            };
            assert_eq!(content[1..3], sent[..]);
            assert_eq!(
                content[0],
                Content::text(format!("[{hidden}]\n\nLatest request, word for word:\n"))
            );
            assert_eq!(content[3], Content::text("\n\nSummary:\nall of it"));
        }

        rows.push(Message::user_text("and then?"));
        let view = history.project_with(&rows, |index| rows[index].clone());
        let newest = view.messages.len() - 1;
        assert_eq!(view.latest_operator_input(), Some(newest));
        assert!(view
            .hidden_request(&rows, newest, 200_000, is_operator_input)
            .is_none());
        assert!(view
            .hidden_request(&rows, newest + 1, 200_000, is_operator_input)
            .is_some());
    }

    #[test]
    fn a_repeated_request_has_no_looked_up_code() {
        let code = turn_notes::looked_up_code("[a.rs]\n1\tfn a() {}");
        let rows = [Message::user_text(format!("[TUI] {code}Change a."))];
        let view = ContextHistory::default().project_with(&rows, |index| rows[index].clone());
        let repeated = view.hidden_request(&rows, 1, 200_000, is_operator_input);
        let Some(Message::User { content, .. }) = repeated else {
            panic!("the only request is hidden");
        };
        assert_eq!(content, [Content::text("[TUI] Change a.")]);
    }

    #[test]
    fn a_request_too_large_to_repeat_whole_says_what_is_missing() {
        let text = format!("START{}END", "x".repeat(400_000));
        let rows = [Message::User {
            content: vec![
                Content::text(text),
                Content::Image {
                    data: "A".repeat(4_000),
                    mime_type: "image/png".into(),
                },
            ],
            timestamp: 0,
        }];
        let view = ContextHistory::default().project_with(&rows, |index| rows[index].clone());
        for (window, tokens) in [(1_000_000, MAX_REQUEST_TOKENS), (32_000, 4_000)] {
            let Some(Message::User { content, .. }) =
                view.hidden_request(&rows, 1, window, is_operator_input)
            else {
                panic!("the only request is hidden");
            };
            let text = content[0].as_text().unwrap();
            assert!(text.starts_with("STARTx") && text.ends_with("xEND"));
            assert!(text.contains("of this request's 400008 bytes were cut here"));
            assert!((tokens * 4..tokens * 4 + 200).contains(&text.len()));
            assert_eq!(
                content[1],
                Content::text("[A picture in this request is not repeated here.]")
            );
        }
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
        summarize(&mut history, 2, "summary");
        assert_eq!(json!(history.project(&rows)), json!(rows));
        assert!(
            !history
                .project_with(&rows, |index| rows[index].clone())
                .summarized
        );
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
        assert_eq!(projected.latest_operator_input(), Some(0));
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
            projected.latest_operator_input(),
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
