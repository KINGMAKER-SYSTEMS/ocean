//! A bounded part of one session's transcript, for clients that open a session
//! at its newest messages and read older ones on demand.

use super::{native_steps, notices, session_head, tool_context_entries, transcript_entry, Session};
use crate::{clamp_list_limit, MAX_LIST_LIMIT};
use ocean_core::{SessionDetail, SessionToolContext, TranscriptCursor};
use ocean_protocol::call_tool::show_targets;
use ocean_protocol::{Content, Message, ToolResultMessage};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

/// A window stops growing once it holds this much text, however few messages
/// that takes.
const WINDOW_BYTES: usize = 1024 * 1024;

/// Which part of a session's transcript to read. With no field set,
/// `GET /v1/sessions/{id}` returns all of it and the raw persisted messages.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub struct SessionWindow {
    /// At most this many messages, the newest ones.
    pub limit: Option<usize>,
    /// Only messages before this one: the `transcript_start` of an earlier
    /// answer.
    pub before: Option<TranscriptCursor>,
    /// Begin with this message whatever the limit, so that what a client reads
    /// again still meets the older messages it holds. Without effect when the
    /// message is gone or too much came after it.
    pub from: Option<TranscriptCursor>,
}

/// The parts of two windows that meet can be joined without a trace: a window
/// never starts with a tool result, whose call would be in the older one, and
/// it holds only component calls that no later call replaced or undid. Between the
/// messages stand the notices that a client shows there, as entries of their own.
pub(crate) fn session_window(mut session: Session, window: SessionWindow) -> SessionDetail {
    show_targets(&mut session.messages);
    let end = match window.before {
        Some(cursor) => row_of(&session, cursor).unwrap_or(0),
        None => session.messages.len(),
    };
    let messages = &session.messages[..end];
    let kept = window
        .from
        .and_then(|cursor| Some((row_of(&session, cursor)?, cursor)))
        .filter(|(row, _)| {
            (window_start(messages, MAX_LIST_LIMIT, 4 * WINDOW_BYTES)..end).contains(row)
        });
    let (start, transcript_start) = kept.map_or_else(
        || {
            let row = window_start(messages, clamp_list_limit(window.limit), WINDOW_BYTES);
            let timestamp = messages.get(row).map(time_of);
            (
                row,
                timestamp.map(|timestamp| TranscriptCursor { row, timestamp }),
            )
        },
        |(row, cursor)| (row, Some(cursor)),
    );
    let mounted = mounted_components(&session.messages);
    let mut transcript = Vec::new();
    let mut tool_context = Vec::new();
    // Where the calls of the latest round begin.
    let mut round = 0;
    for (row, message) in (start..).zip(&messages[start..]) {
        transcript.extend(session.notices_before(row));
        let mut entry = transcript_entry(message);
        match message {
            Message::Assistant(_) => {
                transcript.extend(native_steps::left_out(message).map(notices::entry));
                for (call, result) in native_steps::steps(row, message) {
                    transcript.push(native_steps::entry(result, message, tool_context.len()));
                    tool_context.push(call);
                }
                round = tool_context.len();
                tool_context.extend(tool_calls(message));
            }
            Message::ToolResult(result) => {
                let id = |call: &SessionToolContext| call.tool_call_id == result.tool_call_id;
                entry.call = tool_context[round..]
                    .iter()
                    .position(id)
                    .map(|at| round + at);
            }
            Message::User { .. } => {}
        }
        if component_result(message).is_none() || mounted.contains_key(&row) {
            transcript.push(entry);
        }
        transcript.extend(native_steps::ending(message).map(notices::entry));
    }
    if window.before.is_none() {
        // Said after the newest message.
        transcript.extend(session.notices_before(end));
    }
    let components = mounted.range(..start).map(|(_, call)| call.clone());
    SessionDetail {
        transcript_start,
        has_older: start > 0,
        transcript,
        tool_context,
        components: components.collect(),
        ..session_head(session)
    }
}

/// Where the message a cursor names is now: at its row, or near it when an earlier
/// version, which dropped the oldest messages on save, wrote the file meanwhile.
fn row_of(session: &Session, cursor: TranscriptCursor) -> Option<usize> {
    let rows = session.messages.iter().enumerate();
    rows.filter(|(row, message)| {
        let time = time_of(message);
        // A message stored without a time reads as newer than its session. Its
        // row is all there is to go by.
        let named = time == cursor.timestamp || (time > session.updated_ms && *row == cursor.row);
        named && !matches!(message, Message::ToolResult(_))
    })
    .map(|(row, _)| row)
    .min_by_key(|row| row.abs_diff(cursor.row))
}

fn time_of(message: &Message) -> i64 {
    match message {
        Message::User { timestamp, .. } => *timestamp,
        Message::Assistant(assistant) => assistant.timestamp,
        Message::ToolResult(result) => result.timestamp,
    }
}

fn window_start(messages: &[Message], limit: usize, most_bytes: usize) -> usize {
    let mut start = messages.len();
    let mut bytes = 0;
    while start > 0 {
        let full = messages.len() - start >= limit || bytes >= most_bytes;
        if full && !matches!(messages.get(start), Some(Message::ToolResult(_))) {
            break;
        }
        start -= 1;
        bytes += display_bytes(&messages[start]);
    }
    start
}

fn display_bytes(message: &Message) -> usize {
    let content = match message {
        Message::User { content, .. } => content,
        Message::Assistant(assistant) => &assistant.content,
        Message::ToolResult(result) => &result.content,
    };
    content
        .iter()
        .map(|content| match content {
            Content::Text { text } => text.len(),
            Content::ToolCall { arguments, .. } => arguments.to_string().len(),
            _ => 0,
        })
        .sum::<usize>()
        + native_steps::bytes(message)
}

/// The tool calls a message makes. Results stay out of a window's tool context:
/// their text is already in its transcript.
fn tool_calls(message: &Message) -> Vec<SessionToolContext> {
    match message {
        Message::Assistant(_) => tool_context_entries(message),
        _ => Vec::new(),
    }
}

fn component_result(message: &Message) -> Option<&ToolResultMessage> {
    match message {
        Message::ToolResult(result)
            if !result.is_error
                && matches!(
                    result.tool_name.as_str(),
                    "component_render" | "component_unmount"
                ) =>
        {
            Some(result)
        }
        _ => None,
    }
}

/// The last render of every component that is still on screen, by the row of
/// its result.
fn mounted_components(messages: &[Message]) -> BTreeMap<usize, SessionToolContext> {
    let mut mounted = BTreeMap::<usize, SessionToolContext>::new();
    for (row, message) in messages.iter().enumerate() {
        let Some(result) = component_result(message) else {
            continue;
        };
        let call = messages[..row]
            .iter()
            .rev()
            .find(|message| matches!(message, Message::Assistant(_)))
            .into_iter()
            .flat_map(tool_calls)
            .find(|call| call.tool_call_id == result.tool_call_id);
        let Some(call) = call else { continue };
        let component = |call: &SessionToolContext| {
            let arguments = call.arguments.as_ref()?;
            arguments
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        mounted.retain(|_, earlier| component(earlier) != component(&call));
        if result.tool_name == "component_render" {
            mounted.insert(row, call);
        }
    }
    mounted
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_core::SessionId;
    use serde_json::json;

    fn session(messages: Vec<Message>) -> Session {
        let mut session =
            Session::new_with_route(SessionId::new_v4(), "fake-ok".into(), "fake".into());
        session.replace_messages(messages);
        session
    }

    fn call(id: &str, tool: &str, arguments: Value) -> Message {
        serde_json::from_value(json!({
            "role": "assistant", "api": "anthropic-messages", "provider": "fake",
            "model": "fake-ok", "usage": {}, "stop_reason": "toolUse", "timestamp": 1,
            "content": [{"type": "toolCall", "id": id, "name": tool, "arguments": arguments}]
        }))
        .unwrap()
    }

    fn result(id: &str, tool: &str, text: &str) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: tool.into(),
            content: vec![Content::text(text)],
            is_error: false,
            timestamp: 1,
        })
    }

    fn texts(detail: &SessionDetail) -> Vec<&str> {
        let rows = detail.transcript.iter();
        rows.map(|entry| entry.text.as_str()).collect()
    }

    /// Message `n` was sent at `n` seconds.
    fn numbered(rows: std::ops::Range<i64>) -> Vec<Message> {
        rows.map(|n| Message::User {
            content: vec![Content::text(n.to_string())],
            timestamp: n * 1000,
        })
        .collect()
    }

    fn newest(limit: usize) -> SessionWindow {
        SessionWindow {
            limit: Some(limit),
            ..Default::default()
        }
    }

    #[test]
    fn a_session_opens_at_its_newest_messages_and_reads_back_to_the_first() {
        let session = session(numbered(0..7));
        let mut page = session_window(session.clone(), newest(3));
        assert_eq!(page.turns, 7, "the length of the whole session");
        assert!(page.messages.is_empty());
        let mut pages = vec![texts(&page).join(" ")];
        while page.has_older {
            let before = page.transcript_start;
            page = session_window(
                session.clone(),
                SessionWindow {
                    before,
                    ..newest(3)
                },
            );
            pages.push(texts(&page).join(" "));
        }
        assert_eq!(pages, ["4 5 6", "1 2 3", "0"]);
        let start = String::from(page.transcript_start.unwrap());
        assert_eq!(start, "0-0");
        assert_eq!(
            TranscriptCursor::try_from(start).ok(),
            page.transcript_start
        );
        assert!(TranscriptCursor::try_from("7".to_string()).is_err());
    }

    /// As it was live.
    #[test]
    fn what_a_hook_told_the_model_is_not_what_the_tool_said() {
        let mut answer = result("c", "bash", "built");
        if let Message::ToolResult(answer) = &mut answer {
            let hook = ocean_agent_sdk::turn_notes::hook_context(&["not formatted".into()]);
            answer.content.push(Content::text(hook));
        }
        let session = session(vec![call("c", "bash", json!({})), answer]);
        assert_eq!(texts(&session_window(session, newest(9))), ["", "built"]);
    }

    /// Earlier versions kept only the newest messages, so a cursor can be from
    /// before a cut: the row that it names then holds another message.
    #[test]
    fn a_page_meets_the_one_after_it_when_rows_have_moved() {
        let opened = session_window(session(numbered(0..10)), newest(3));
        assert_eq!(texts(&opened), ["7", "8", "9"]);
        let before = SessionWindow {
            before: opened.transcript_start,
            ..newest(3)
        };
        let older = |rows| texts(&session_window(session(numbered(rows)), before)).join(" ");
        assert_eq!(older(0..10), "4 5 6");
        assert_eq!(older(4..14), "4 5 6");
        assert_eq!(older(6..16), "6");
        assert_eq!(older(8..18), "", "it is gone, and so is what came before");

        let mut untimed = session(numbered(0..10));
        untimed.updated_ms = -1;
        for message in &mut untimed.messages {
            let Message::User { timestamp, .. } = message else {
                unreachable!()
            };
            *timestamp += 1;
        }
        assert_eq!(texts(&session_window(untimed, before)), ["4", "5", "6"]);
    }

    #[test]
    fn a_reload_begins_where_the_client_s_window_did() {
        let opened = session_window(session(numbered(0..10)), newest(3));
        let again = SessionWindow {
            from: opened.transcript_start,
            ..newest(3)
        };
        let grown = session_window(session(numbered(4..16)), again);
        assert_eq!(texts(&grown).join(" "), "7 8 9 10 11 12 13 14 15");
        assert_eq!(grown.transcript_start, opened.transcript_start);
        assert!(grown.has_older);

        let moved_on = session_window(session(numbered(8..20)), again);
        assert_eq!(texts(&moved_on), ["17", "18", "19"]);
        let much_later = 10 + MAX_LIST_LIMIT as i64;
        let too_long = session_window(session(numbered(0..much_later)), again);
        assert_eq!(too_long.transcript.len(), 3);
    }

    #[test]
    fn a_window_holds_the_call_of_every_tool_result() {
        let session = session(vec![
            Message::user_text("go"),
            call("a", "bash", json!({"command": "ls"})),
            result("a", "bash", "one"),
            result("a", "bash", "two"),
        ]);
        let window = session_window(session, newest(1));
        assert_eq!(window.transcript_start.unwrap().row, 1);
        assert_eq!(texts(&window), ["", "one", "two"]);
        assert_eq!(window.tool_context.len(), 1, "results are not repeated");
        assert_eq!(
            window.tool_context[0].arguments,
            Some(json!({"command": "ls"}))
        );
    }

    #[test]
    fn a_result_names_its_call_when_every_round_numbers_them_anew() {
        let session = session(vec![
            call("1", "bash", json!({"command": "first"})),
            result("1", "bash", "one"),
            call("1", "bash", json!({"command": "never ended"})),
            call("1", "bash", json!({"command": "last"})),
            result("1", "bash", "two"),
            result("9", "bash", "whose call is gone"),
        ]);
        let window = session_window(session, newest(9));
        let results = window
            .transcript
            .iter()
            .filter(|entry| entry.role == "tool");
        assert_eq!(
            results.map(|entry| entry.call).collect::<Vec<_>>(),
            [Some(0), Some(2), None]
        );
    }

    #[test]
    fn a_few_huge_messages_fill_a_window() {
        let start_row = |session| {
            let window = session_window(session, newest(100));
            window.transcript_start.unwrap().row
        };
        let huge = "x".repeat(WINDOW_BYTES / 2);
        let messages = (0..9).map(|_| Message::user_text(&huge)).collect();
        assert_eq!(start_row(session(messages)), 7);
        let calls = (0..9).map(|_| call("a", "write", json!({"text": huge})));
        assert_eq!(start_row(session(calls.collect())), 7);
    }

    /// A component drawn three times and one that was closed again: only what
    /// is on screen now is in any window, once.
    #[test]
    fn windows_agree_on_the_components_on_screen() {
        let draw = |call_id: &str, id: &str, props: Value| {
            [
                call(
                    call_id,
                    "component_render",
                    json!({"id": id, "kind": "stat", "props": props}),
                ),
                result(call_id, "component_render", "rendered"),
            ]
        };
        let mut messages = Vec::new();
        // Some providers number their calls from one in every round.
        messages.extend(draw("1", "score", json!(1)));
        messages.extend(draw("1", "board", json!({"placement": "pinned"})));
        messages.extend(draw("1", "gone", json!(0)));
        messages.extend(draw("1", "score", json!(2)));
        messages.push(call("1", "component_unmount", json!({"id": "gone"})));
        messages.push(result("1", "component_unmount", "removed"));
        messages.push(Message::user_text("newest"));
        let session = session(messages);

        let rendered = |calls: &[SessionToolContext]| {
            let ids = calls.iter().map(|call| call.arguments.clone().unwrap());
            ids.map(|arguments| (arguments["id"].clone(), arguments["props"].clone()))
                .collect::<Vec<_>>()
        };
        let window = session_window(session.clone(), newest(1));
        assert_eq!(texts(&window), ["newest"]);
        assert_eq!(
            rendered(&window.components),
            [
                (json!("board"), json!({"placement": "pinned"})),
                (json!("score"), json!(2))
            ]
        );
        let all = session_window(session, newest(100));
        assert!(all.components.is_empty());
        let shown = texts(&all).into_iter().filter(|text| *text == "rendered");
        assert_eq!(shown.count(), 2);
        assert!(!texts(&all).contains(&"removed"));
    }
}
