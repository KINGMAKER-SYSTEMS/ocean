//! Prompt assembly for the native CLIs (Antigravity, Grok and Cursor).
//!
//! A native CLI receives the whole Ocean conversation as one JSON document and
//! cuts it at its own input limit, which can remove the newest request. The
//! document is kept under that limit instead: older large tool results are
//! shortened first, then the oldest messages are dropped, each call together
//! with its results, and a note marks the spot. The system text and everything
//! from the newest user message on are never cut: if they alone are over the
//! limit, Antigravity gets an error, and Grok and Cursor get them whole.
use crate::{session_goal, types::*, Error, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

const INSTRUCTION: &str = "Continue this Ocean conversation. Use your native tools as needed.";

// Limits for the whole JSON document, in UTF-8 bytes.

/// `agy` replaces the tail of a stream-json user message with
/// `<truncated N bytes>` once it passes about 200,000 characters. Counting
/// bytes never undercounts characters.
const ANTIGRAVITY_LIMIT: usize = 150_000;
/// Measured: Grok took a prompt of 98,310 bytes whole and cut one of 100,442
/// bytes. It removes the middle of the prompt.
const GROK_LIMIT: usize = 98_000;
/// Not measured: Cursor borrows Grok's number.
const CURSOR_LIMIT: usize = GROK_LIMIT;

/// An older tool result above this size is cut down to its head before any message is dropped.
const LARGE_TOOL_RESULT: usize = 8_000;
/// Leading characters kept from a shortened tool result.
const TOOL_RESULT_HEAD: usize = 2_000;
const TOOL_RESULT_NOTE: &str =
    "\n[Ocean: tool result shortened to fit this provider's prompt limit]";

/// The most that a native CLI is sent, in bytes of one JSON document. A caller that
/// writes the system text has to leave room for the conversation.
pub fn native_cli_prompt_limit(provider: &str) -> usize {
    match provider {
        "antigravity" => ANTIGRAVITY_LIMIT,
        "grok" => GROK_LIMIT,
        _ => CURSOR_LIMIT,
    }
}

pub(super) struct Prompt {
    /// The one JSON document that the provider receives.
    pub text: String,
    /// How many messages are in it only in part.
    pub shortened: usize,
    /// How many are not in it.
    pub removed: usize,
    /// It is over the limit without them too, so the program may cut it.
    pub too_long: bool,
}

pub(super) fn build(provider: &str, context: &Context) -> Result<Prompt> {
    build_within(provider, context, native_cli_prompt_limit(provider))
}

fn build_within(provider: &str, context: &Context, limit: usize) -> Result<Prompt> {
    let messages = &context.messages;
    // The newest part: never shortened or dropped.
    let newest = messages
        .iter()
        .rposition(|message| matches!(message, Message::User { .. }))
        .unwrap_or(messages.len().saturating_sub(1));
    let mut conversation: Vec<Value> = messages.iter().map(lean).collect();
    // Each message adds its own size and a comma, except that the last has no comma.
    let mut sizes: Vec<usize> = conversation.iter().map(size_with_comma).collect();
    let before = document(context, &[])?.len() + sizes.iter().sum::<usize>()
        - usize::from(!messages.is_empty());
    let mut bytes = before;

    let mut shortened = Vec::new();
    for index in 0..newest {
        if bytes <= limit {
            break;
        }
        if let Some(short) = shortened_tool_result(&messages[index]) {
            conversation[index] = lean(&short);
            bytes -= sizes[index];
            sizes[index] = size_with_comma(&conversation[index]);
            bytes += sizes[index];
            shortened.push(index);
        }
    }

    let groups = groups(messages);
    let needed: HashSet<usize> = groups[newest..].iter().copied().collect();
    // Drops the oldest messages until the rest fits together with the note about
    // them, which states `goal` once the message with the goal is dropped.
    let drop_oldest = |goal: Option<(usize, &str)>| {
        let mut bytes = bytes;
        let mut kept = vec![true; messages.len()];
        let mut removed = 0;
        let mut note: Option<(usize, Value)> = None;
        let mut note_size = 0;
        for group in 0..newest {
            if bytes + note_size <= limit {
                break;
            }
            if groups[group] != group || needed.contains(&group) {
                continue;
            }
            for index in (group..newest).filter(|index| groups[*index] == group) {
                kept[index] = false;
                bytes -= sizes[index];
                removed += 1;
            }
            let removed_goal = goal
                .filter(|(index, _)| !kept[*index])
                .map(|(_, block)| block);
            let text = removed_note(removed, removed_goal);
            note_size = size_with_comma(&text);
            note = Some((note.map_or(group, |(at, _)| at), text));
        }
        (kept, removed, note, bytes + note_size)
    };
    // Each turn's own message states the goal. Only a message sent into a running
    // turn can leave the current statement in the part that is removed, and then
    // the note states it.
    let goal = session_goal::newest(messages).filter(|(_, block)| session_goal::is_active(block));
    let (mut kept, mut removed, mut note, mut bytes) = drop_oldest(goal);
    if goal.is_some() && bytes > limit {
        // The goal does not fit, so no message is dropped to make room for it.
        (kept, removed, note, bytes) = drop_oldest(None);
    }

    let fits = bytes <= limit;
    if !fits && provider == "antigravity" {
        return Err(Error::Other(format!(
            "antigravity prompt limit exceeded: the system prompt and the newest messages do not fit in {limit} bytes; shorten the newest message"
        )));
    }
    let shortened = shortened.iter().filter(|index| kept[**index]).count();
    if before > limit {
        // Sizes and counts only, never message text.
        let outcome = if fits {
            "native prompt trimmed to fit the provider limit"
        } else {
            "native prompt is over the provider limit without its older messages; the CLI may cut it"
        };
        tracing::warn!(
            provider,
            limit,
            bytes_before = before,
            bytes_after = bytes,
            shortened,
            removed,
            "{outcome}"
        );
    }
    let mut sent = Vec::with_capacity(messages.len() - removed + 1);
    for (index, message) in conversation.into_iter().enumerate() {
        if let Some((_, note)) = note.take_if(|(at, _)| *at == index) {
            sent.push(note);
        }
        if kept[index] {
            sent.push(message);
        }
    }
    let text = document(context, &sent)?;
    debug_assert_eq!(text.len(), bytes);
    Ok(Prompt {
        text,
        shortened,
        removed,
        too_long: !fits,
    })
}

fn document(context: &Context, conversation: &[Value]) -> Result<String> {
    Ok(serde_json::to_string(&json!({
        "system": context.system_prompt, "conversation": conversation, "instruction": INSTRUCTION
    }))?)
}

fn size_with_comma(message: &Value) -> usize {
    message.to_string().len() + 1
}

/// The parts of a message a native CLI can use. Thinking, signatures, usage,
/// route metadata, stop reasons and timestamps only take up prompt space.
pub(super) fn lean(message: &Message) -> Value {
    let (role, content) = match message {
        Message::User { content, .. } => ("user", content),
        Message::Assistant(assistant) => ("assistant", &assistant.content),
        Message::ToolResult(result) => ("toolResult", &result.content),
    };
    let content: Vec<Value> = content
        .iter()
        .filter_map(|content| match content {
            Content::Text { text } => Some(json!({"type": "text", "text": text})),
            Content::Image { .. } => Some(json!({"type": "text", "text": "[image not shown]"})),
            Content::ToolCall {
                id,
                name,
                arguments,
                ..
            } => Some(json!({"type": "toolCall", "id": id, "name": name, "arguments": arguments})),
            Content::Thinking { .. } => None,
        })
        .collect();
    let mut lean = json!({"role": role, "content": content});
    if let Message::ToolResult(result) = message {
        lean["tool_call_id"] = json!(result.tool_call_id);
        lean["is_error"] = json!(result.is_error);
    }
    lean
}

/// For each message, the index of the message it is dropped with: a tool
/// result belongs to the latest earlier call with its id, or to the message
/// before it when that call is gone. Every other message stands alone.
fn groups(messages: &[Message]) -> Vec<usize> {
    let mut calls: HashMap<&str, usize> = HashMap::new();
    let mut groups: Vec<usize> = Vec::with_capacity(messages.len());
    for (index, message) in messages.iter().enumerate() {
        calls.extend(tool_call_ids(message).into_iter().map(|id| (id, index)));
        groups.push(match tool_result_id(message) {
            Some(id) => calls.get(id).or(groups.last()).copied().unwrap_or(index),
            None => index,
        });
    }
    groups
}

fn tool_call_ids(message: &Message) -> Vec<&str> {
    match message {
        Message::Assistant(assistant) => assistant
            .content
            .iter()
            .filter_map(|content| match content {
                Content::ToolCall { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn tool_result_id(message: &Message) -> Option<&str> {
    match message {
        Message::ToolResult(result) => Some(result.tool_call_id.as_str()),
        _ => None,
    }
}

/// A large old tool result reduced to the head of its text, cut on a character boundary.
fn shortened_tool_result(message: &Message) -> Option<Message> {
    let Message::ToolResult(result) = message else {
        return None;
    };
    if lean(message).to_string().len() <= LARGE_TOOL_RESULT {
        return None;
    }
    let mut head: String = result
        .content
        .iter()
        .filter_map(Content::as_text)
        .flat_map(str::chars)
        .take(TOOL_RESULT_HEAD)
        .collect();
    head.push_str(TOOL_RESULT_NOTE);
    Some(Message::ToolResult(ToolResultMessage {
        content: vec![Content::text(head)],
        ..result.clone()
    }))
}

/// Marks the spot in the conversation where older history was removed. `goal` is
/// the current session goal block when it was removed with that history.
fn removed_note(messages: usize, goal: Option<&str>) -> Value {
    let noun = if messages == 1 { "message" } else { "messages" };
    let mut text =
        format!("Ocean removed {messages} older {noun} to fit this provider's prompt limit");
    if let Some(goal) = goal {
        text.push('\n');
        text.push_str(goal.trim_end());
    }
    // A user-role note: `agy` accepts only user and assistant turns.
    json!({
        "role": "user",
        "content": [{
            "type": "text",
            "text": text,
        }]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEWEST: &str = "NEWEST MARKER";
    const PROVIDERS: [&str; 3] = ["antigravity", "grok", "cursor"];

    fn build(provider: &str, context: &Context) -> Result<String> {
        Ok(super::build(provider, context)?.text)
    }

    fn build_within(provider: &str, context: &Context, limit: usize) -> Result<String> {
        Ok(super::build_within(provider, context, limit)?.text)
    }

    fn assistant_with(content: Vec<Content>) -> Message {
        Message::Assistant(AssistantMessage {
            content,
            api: "test-api".into(),
            provider: "test-provider".into(),
            model: "test-model".into(),
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            native_run: None,
            timestamp: 0,
        })
    }

    fn assistant(text: &str) -> Message {
        assistant_with(vec![Content::text(text)])
    }

    fn call_content(id: &str, arguments: Value) -> Content {
        Content::ToolCall {
            id: id.into(),
            name: "bash".into(),
            arguments,
            thought_signature: Some("test-signature".into()),
        }
    }

    fn call(id: &str, arguments: Value) -> Message {
        assistant_with(vec![call_content(id, arguments)])
    }

    fn tool_result(id: &str, text: &str) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: "bash".into(),
            content: vec![Content::text(text)],
            is_error: false,
            timestamp: 0,
        })
    }

    fn context(system: &str, messages: Vec<Message>) -> Context {
        Context {
            system_prompt: Some(system.into()),
            messages,
            ..Default::default()
        }
    }

    /// `pairs` call/result pairs, each result filled with `fill`, then `newest`.
    fn tool_history(pairs: usize, fill: &str, newest: &str) -> Vec<Message> {
        (0..pairs)
            .flat_map(|i| {
                let id = format!("call-{i}");
                [call(&id, json!({})), tool_result(&id, fill)]
            })
            .chain([Message::user_text(newest)])
            .collect()
    }

    /// `turns` alternating user and assistant messages of `chars` characters, then `newest`.
    fn chat_history(turns: usize, chars: usize, newest: &str) -> Vec<Message> {
        (0..turns)
            .map(|i| {
                let text = format!("{i:<chars$}");
                if i % 2 == 0 {
                    Message::user_text(text)
                } else {
                    assistant(&text)
                }
            })
            .chain([Message::user_text(newest)])
            .collect()
    }

    fn conversation(prompt: &str) -> Vec<Value> {
        serde_json::from_str::<Value>(prompt).unwrap()["conversation"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn text(message: &Value) -> &str {
        message["content"][0]["text"].as_str().unwrap_or_default()
    }

    fn notes(conversation: &[Value]) -> Vec<&str> {
        conversation
            .iter()
            .map(text)
            .filter(|text| text.starts_with("Ocean removed "))
            .collect()
    }

    fn call_ids(conversation: &[Value]) -> Vec<&str> {
        conversation
            .iter()
            .filter_map(|message| message["content"].as_array())
            .flatten()
            .filter(|content| content["type"] == "toolCall")
            .filter_map(|content| content["id"].as_str())
            .collect()
    }

    /// Every remaining tool result still has its call.
    fn assert_results_keep_their_calls(conversation: &[Value]) {
        let calls = call_ids(conversation);
        for message in conversation {
            if message["role"] == "toolResult" {
                assert!(
                    calls.contains(&message["tool_call_id"].as_str().unwrap()),
                    "{message}"
                );
            }
        }
    }

    #[test]
    fn tool_call_ids_lists_assistant_tool_calls_in_order() {
        let message = assistant_with(vec![
            Content::text("working"),
            call_content("call-a", Value::Null),
            call_content("call-b", Value::Null),
        ]);
        assert_eq!(tool_call_ids(&message), vec!["call-a", "call-b"]);
        assert!(tool_call_ids(&Message::user_text("call-a")).is_empty());
        assert!(tool_call_ids(&tool_result("call-a", "ok")).is_empty());
    }

    #[test]
    fn tool_result_id_is_set_only_for_tool_results() {
        assert_eq!(tool_result_id(&tool_result("call-a", "ok")), Some("call-a"));
        assert_eq!(tool_result_id(&Message::user_text("call-a")), None);
        assert_eq!(tool_result_id(&assistant_with(vec![])), None);
    }

    #[test]
    fn shortened_tool_result_ignores_non_results_and_small_results() {
        assert!(shortened_tool_result(&Message::user_text("x".repeat(20_000))).is_none());
        assert!(shortened_tool_result(&tool_result("call-a", "small output")).is_none());
    }

    #[test]
    fn shortened_tool_result_keeps_head_on_a_char_boundary_and_the_id() {
        // Three-byte characters: 3_000 of them is 9_000 bytes, over the 8_000-byte threshold.
        let big = "界".repeat(3_000);
        let Some(Message::ToolResult(short)) = shortened_tool_result(&tool_result("call-a", &big))
        else {
            panic!("large tool result must be shortened");
        };
        assert_eq!(short.tool_call_id, "call-a");
        assert_eq!(short.content.len(), 1);
        let text = short.content[0].as_text().unwrap();
        assert_eq!(
            text,
            format!("{}{}", "界".repeat(TOOL_RESULT_HEAD), TOOL_RESULT_NOTE)
        );
        assert!(text.starts_with("界"));
        assert!(text.contains("[Ocean: tool result shortened"));
    }

    #[test]
    fn removed_note_uses_singular_and_plural_wording_as_user_role() {
        let one = removed_note(1, None);
        assert_eq!(one["role"], "user");
        assert_eq!(
            text(&one),
            "Ocean removed 1 older message to fit this provider's prompt limit"
        );

        let three = removed_note(3, None);
        assert_eq!(three["role"], "user");
        assert_eq!(
            text(&three),
            "Ocean removed 3 older messages to fit this provider's prompt limit"
        );
    }

    #[test]
    fn a_short_history_is_sent_whole_in_the_lean_shape() {
        let mut failed = tool_result("c1", "output");
        if let Message::ToolResult(result) = &mut failed {
            result.is_error = true;
            result.content.push(Content::Image {
                data: "aW1hZ2U=".into(),
                mime_type: "image/png".into(),
            });
        }
        let messages = vec![
            Message::user_text("first"),
            assistant_with(vec![
                Content::Thinking {
                    thinking: "private reasoning".into(),
                    thinking_signature: Some("test-signature".into()),
                },
                Content::text("looking"),
                call_content("c1", json!({"command": "ls"})),
            ]),
            failed,
            Message::user_text(NEWEST),
        ];
        let context = context("system", messages);
        for provider in PROVIDERS {
            let prompt = build(provider, &context).unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&prompt).unwrap(),
                json!({
                    "system": "system",
                    "conversation": [
                        {"role": "user", "content": [{"type": "text", "text": "first"}]},
                        {"role": "assistant", "content": [
                            {"type": "text", "text": "looking"},
                            {"type": "toolCall", "id": "c1", "name": "bash",
                             "arguments": {"command": "ls"}},
                        ]},
                        {"role": "toolResult", "tool_call_id": "c1", "is_error": true, "content": [
                            {"type": "text", "text": "output"},
                            {"type": "text", "text": "[image not shown]"},
                        ]},
                        {"role": "user", "content": [{"type": "text", "text": NEWEST}]},
                    ],
                    "instruction": INSTRUCTION,
                }),
                "{provider}"
            );
            for left_out in ["usage", "timestamp", "thinking", "reasoning", "signature"] {
                assert!(!prompt.contains(left_out), "{provider} sent {left_out}");
            }
        }
    }

    #[test]
    fn antigravity_prompt_trims_oversized_history_and_keeps_the_newest_message() {
        let prompt = build(
            "antigravity",
            &context("system", tool_history(100, &"x".repeat(20_000), NEWEST)),
        )
        .unwrap();
        assert!(prompt.len() <= ANTIGRAVITY_LIMIT, "{} bytes", prompt.len());
        let value: Value = serde_json::from_str(&prompt).unwrap();
        assert_eq!(value["system"], "system");
        assert_eq!(value["instruction"], INSTRUCTION);
        let conversation = conversation(&prompt);
        assert_eq!(text(conversation.last().unwrap()), NEWEST);
        let results: Vec<&Value> = conversation
            .iter()
            .filter(|message| message["role"] == "toolResult")
            .collect();
        assert!(
            results.len() > 40 && results.len() < 100,
            "{} results kept",
            results.len()
        );
        // The kept pairs, the note and the newest message.
        assert_eq!(conversation.len(), results.len() * 2 + 2);
        assert_eq!(
            notes(&conversation),
            [format!(
                "Ocean removed {} older messages to fit this provider's prompt limit",
                (100 - results.len()) * 2
            )]
        );
        assert_results_keep_their_calls(&conversation);
        for message in results {
            assert!(text(message).ends_with(TOOL_RESULT_NOTE));
        }
    }

    #[test]
    fn antigravity_prompt_never_splits_multibyte_text() {
        let newest = "最新のメッセージ 🏆 ça va";
        let messages = tool_history(40, &"日本語é".repeat(5_000), newest);
        let prompt = build("antigravity", &context("システム", messages)).unwrap();
        assert!(prompt.len() <= ANTIGRAVITY_LIMIT, "{} bytes", prompt.len());
        let value: Value = serde_json::from_str(&prompt).unwrap();
        assert_eq!(value["system"], "システム");
        let conversation = conversation(&prompt);
        assert_eq!(text(conversation.last().unwrap()), newest);
        assert_results_keep_their_calls(&conversation);
        for message in conversation
            .iter()
            .filter(|message| message["role"] == "toolResult")
        {
            let text = text(message);
            assert!(text.starts_with("日本語é"));
            assert_eq!(
                text.chars().count(),
                TOOL_RESULT_HEAD + TOOL_RESULT_NOTE.chars().count()
            );
        }
    }

    #[test]
    fn antigravity_prompt_refuses_an_oversized_newest_message() {
        let messages = vec![
            Message::user_text("old"),
            Message::user_text("y".repeat(ANTIGRAVITY_LIMIT)),
            tool_result("c1", "result after the newest message"),
        ];
        let error = build("antigravity", &context("system", messages)).unwrap_err();
        assert_eq!(
            error.to_string(),
            "antigravity prompt limit exceeded: the system prompt and the newest messages do not fit in 150000 bytes; shorten the newest message"
        );
    }

    #[test]
    fn a_call_stays_when_its_result_follows_the_newest_message() {
        let messages = vec![
            call("kept", json!({})),
            call("dropped", json!({"command": "k".repeat(ANTIGRAVITY_LIMIT)})),
            tool_result("dropped", "old output"),
            Message::user_text(NEWEST),
            tool_result("kept", "late output"),
        ];
        let context = context("system", messages);
        for provider in PROVIDERS {
            let conversation = conversation(&build(provider, &context).unwrap());
            assert_results_keep_their_calls(&conversation);
            assert_eq!(call_ids(&conversation), ["kept"], "{provider}");
            assert_eq!(conversation.last().unwrap()["tool_call_id"], "kept");
            assert_eq!(
                notes(&conversation),
                ["Ocean removed 2 older messages to fit this provider's prompt limit"]
            );
        }
    }

    #[test]
    fn a_90_000_byte_conversation_is_sent_with_every_message() {
        let messages = chat_history(90, 1_000, NEWEST);
        let count = messages.len();
        let context = context("system", messages);
        for provider in ["grok", "cursor"] {
            let prompt = build(provider, &context).unwrap();
            assert!(
                (90_000..=98_000).contains(&prompt.len()),
                "{} bytes",
                prompt.len()
            );
            let conversation = conversation(&prompt);
            assert_eq!(conversation.len(), count, "{provider}");
            assert!(notes(&conversation).is_empty());
        }
    }

    #[test]
    fn a_190_000_byte_conversation_fits_and_keeps_the_newest_message() {
        let newest = format!("start {} end", "needs the whole thing ".repeat(200));
        let messages = chat_history(186, 1_000, &newest);
        let count = messages.len();
        let context = context("system", messages);
        for provider in ["grok", "cursor"] {
            assert!(
                build_within(provider, &context, usize::MAX).unwrap().len() > 190_000,
                "{provider}"
            );
            let prompt = build(provider, &context).unwrap();
            assert!(prompt.len() <= 98_000, "{} bytes", prompt.len());
            // Only as much as needed goes: one more message would not fit.
            assert!(prompt.len() > 96_000, "{} bytes", prompt.len());
            let conversation = conversation(&prompt);
            assert_eq!(text(conversation.last().unwrap()), newest);
            let removed = count - (conversation.len() - 1);
            assert_eq!(
                notes(&conversation),
                [format!(
                    "Ocean removed {removed} older messages to fit this provider's prompt limit"
                )]
            );
            assert!(text(&conversation[0]).starts_with("Ocean removed "));
        }
    }

    #[test]
    fn a_large_system_text_leaves_room_for_short_messages() {
        let context = context(
            &"s".repeat(70_000),
            vec![
                Message::user_text("hi"),
                assistant("hello"),
                Message::user_text("go"),
            ],
        );
        for provider in PROVIDERS {
            let conversation = conversation(&build(provider, &context).unwrap());
            assert_eq!(
                conversation.iter().map(text).collect::<Vec<_>>(),
                ["hi", "hello", "go"],
                "{provider}"
            );
        }
    }

    /// A user message as ocean-agent composes it: flag, goal block, own words.
    fn with_goal(body: &str, prompt: &str) -> Message {
        let (header, footer) = (session_goal::HEADER, session_goal::FOOTER);
        Message::user_text(format!("[TUI] {header}{body}{footer}{prompt}"))
    }

    fn active_goal(text: &str) -> String {
        format!(
            "Keep working toward it.{}\"{text}\"",
            session_goal::ACTIVE_LINE
        )
    }

    /// A message sent into a running turn carries no goal, so the turn's own
    /// message, removed here for its size, is the only one that states it.
    #[test]
    fn a_goal_only_a_removed_message_states_moves_to_the_note() {
        let old = with_goal(&active_goal("the old one"), "first");
        let goal = active_goal("ship the parser");
        let large = "x ".repeat(ANTIGRAVITY_LIMIT);
        let steer = Message::user_text("also run the tests");
        for provider in PROVIDERS {
            let running = context(
                "system",
                vec![
                    old.clone(),
                    with_goal(&goal, &large),
                    assistant("working"),
                    steer.clone(),
                ],
            );
            let sent = conversation(&build(provider, &running).unwrap());
            let (header, footer) = (session_goal::HEADER, session_goal::FOOTER);
            assert_eq!(
                sent.iter().map(text).collect::<Vec<_>>(),
                [
                    format!(
                        "Ocean removed 2 older messages to fit this provider's prompt limit\n{header}{goal}{}",
                        footer.trim_end()
                    )
                    .as_str(),
                    "working",
                    "also run the tests"
                ],
                "{provider}"
            );

            // The same turn after the goal ended: nothing is presented as active.
            let ended = context(
                "system",
                vec![
                    old.clone(),
                    with_goal("The earlier goal has ended.", &large),
                    assistant("working"),
                    steer.clone(),
                ],
            );
            let prompt = build(provider, &ended).unwrap();
            assert_eq!(
                notes(&conversation(&prompt)),
                ["Ocean removed 2 older messages to fit this provider's prompt limit"]
            );
            assert!(!prompt.contains("goal"), "{provider}");
        }
    }

    #[test]
    fn a_goal_the_newest_message_states_is_not_repeated_in_the_note() {
        let goal = active_goal("ship the parser");
        let mut messages: Vec<Message> = (0..60)
            .map(|i| with_goal(&goal, &format!("{i:<4000}")))
            .collect();
        messages.push(with_goal(&goal, NEWEST));
        let context = context("system", messages);
        for provider in PROVIDERS {
            let sent = conversation(&build(provider, &context).unwrap());
            let [note] = notes(&sent)[..] else {
                panic!("{provider}: one note expected");
            };
            assert!(!note.contains("goal"), "{provider}: {note}");
            assert!(text(sent.last().unwrap()).contains(&goal));
        }
    }

    /// With room for the newest request but not for the goal as well, the
    /// request is sent and the prompt stays within the limit.
    #[test]
    fn the_newest_request_comes_before_a_removed_goal() {
        let goal = active_goal(&"g".repeat(3_000));
        for (provider, limit) in [
            ("antigravity", ANTIGRAVITY_LIMIT),
            ("grok", GROK_LIMIT),
            ("cursor", CURSOR_LIMIT),
        ] {
            let steer = "s".repeat(limit - 1_000);
            let context = context(
                "system",
                vec![with_goal(&goal, "start"), Message::user_text(steer.clone())],
            );
            let prompt = build(provider, &context).unwrap();
            assert!(prompt.len() <= limit, "{provider}: {}", prompt.len());
            assert_eq!(
                conversation(&prompt).iter().map(text).collect::<Vec<_>>(),
                [
                    "Ocean removed 1 older message to fit this provider's prompt limit",
                    steer.as_str()
                ],
                "{provider}"
            );
        }
    }

    /// A goal that does not fit even alone is left out, and no message that does
    /// fit is dropped to make room for it.
    #[test]
    fn a_goal_that_does_not_fit_costs_no_recent_message() {
        let goal = with_goal(&active_goal(&"g".repeat(3_900)), "start");
        let replies: Vec<String> = (0..5).map(|i| format!("{i:<500}")).collect();
        let steer = "also run the tests";
        for (provider, limit) in [
            ("antigravity", ANTIGRAVITY_LIMIT),
            ("grok", GROK_LIMIT),
            ("cursor", CURSOR_LIMIT),
        ] {
            let mut messages = vec![goal.clone()];
            messages.extend(replies.iter().map(|reply| assistant(reply)));
            messages.push(Message::user_text(steer));
            let context = context(&"s".repeat(limit - 4_000), messages);
            let prompt = build(provider, &context).unwrap();
            assert!(prompt.len() <= limit, "{provider}: {}", prompt.len());
            let mut expected =
                vec!["Ocean removed 1 older message to fit this provider's prompt limit"];
            expected.extend(replies.iter().map(String::as_str));
            expected.push(steer);
            assert_eq!(
                conversation(&prompt).iter().map(text).collect::<Vec<_>>(),
                expected,
                "{provider}"
            );
        }
    }

    #[test]
    fn an_oversized_latest_message_is_never_cut() {
        let latest = format!("{} tail-marker", "x".repeat(200_000));
        let context = context(
            "system",
            vec![
                Message::user_text("old"),
                assistant("older"),
                Message::user_text(latest.clone()),
            ],
        );
        for provider in ["grok", "cursor"] {
            let prompt = build(provider, &context).unwrap();
            let conversation = conversation(&prompt);
            assert_eq!(
                conversation.iter().map(text).collect::<Vec<_>>(),
                [
                    "Ocean removed 2 older messages to fit this provider's prompt limit",
                    latest.as_str()
                ],
                "{provider}"
            );
            assert_eq!(
                serde_json::from_str::<Value>(&prompt).unwrap()["system"],
                "system"
            );
            assert!(super::build(provider, &context).unwrap().too_long);
        }
    }

    #[test]
    fn an_oversized_only_message_is_sent_without_a_note() {
        let latest = "x".repeat(200_000);
        let context = context("system", vec![Message::user_text(latest.clone())]);
        let conversation = conversation(&build("grok", &context).unwrap());
        assert_eq!(
            conversation.iter().map(text).collect::<Vec<_>>(),
            [latest.as_str()]
        );
    }

    #[test]
    fn kept_tail_never_starts_on_an_orphan_tool_result() {
        let mut messages = vec![Message::user_text("start")];
        for _ in 0..10 {
            messages.push(assistant(&"call ".repeat(2_000)));
            messages.push(tool_result("t1", &"out ".repeat(2_000)));
        }
        messages.push(Message::user_text("latest"));
        messages.push(assistant("working"));
        messages.push(tool_result("t1", "done"));
        let context = context("system", messages);
        for provider in PROVIDERS {
            let conversation = conversation(&build_within(provider, &context, 12_000).unwrap());
            assert_eq!(
                conversation.iter().map(text).collect::<Vec<_>>(),
                [
                    "Ocean removed 21 older messages to fit this provider's prompt limit",
                    "latest",
                    "working",
                    "done"
                ],
                "{provider}"
            );
            assert_eq!(conversation.last().unwrap()["role"], "toolResult");
        }
    }

    #[test]
    fn a_reused_call_id_only_drops_the_results_of_the_removed_call() {
        // Some routes number calls per response, so the same id comes back every turn.
        let messages: Vec<Message> = (0..10)
            .flat_map(|i| {
                [
                    call("call_0", json!({})),
                    tool_result("call_0", &format!("{i}{}", "r".repeat(1_000))),
                ]
            })
            .chain([Message::user_text(NEWEST)])
            .collect();
        let context = context("system", messages);
        for provider in PROVIDERS {
            let conversation = conversation(&build_within(provider, &context, 6_000).unwrap());
            let calls = call_ids(&conversation).len();
            let results = conversation
                .iter()
                .filter(|message| message["role"] == "toolResult")
                .count();
            assert_eq!(calls, results, "{provider}");
            assert!((1..10).contains(&results), "{provider} kept {results}");
            let fitted = super::build_within(provider, &context, 6_000).unwrap();
            assert!(fitted.removed > 0 && !fitted.too_long);
        }
    }

    #[test]
    fn the_newest_message_stays_when_no_user_message_is_left() {
        let mut messages = tool_history(10, &"r".repeat(1_000), NEWEST);
        messages.pop();
        let context = context("system", messages);
        // Too small even for one pair: the newest result and its call are all that is left.
        let conversation = conversation(&build_within("grok", &context, 200).unwrap());
        assert_eq!(call_ids(&conversation), ["call-9"]);
        assert_eq!(conversation.last().unwrap()["tool_call_id"], "call-9");
        assert_eq!(
            notes(&conversation),
            ["Ocean removed 18 older messages to fit this provider's prompt limit"]
        );
    }

    #[test]
    fn the_limit_counts_every_byte_of_the_document() {
        let context = context("sys\n\"é\"", chat_history(6, 400, "é\n\"quoted\""));
        for provider in PROVIDERS {
            let whole = build_within(provider, &context, usize::MAX).unwrap();
            assert_eq!(
                build_within(provider, &context, whole.len()).unwrap(),
                whole,
                "{provider}"
            );
            let trimmed = build_within(provider, &context, whole.len() - 1).unwrap();
            assert!(trimmed.len() < whole.len());
            assert_eq!(
                notes(&conversation(&trimmed)),
                ["Ocean removed 1 older message to fit this provider's prompt limit"]
            );
        }
    }

    #[test]
    fn an_empty_conversation_is_sent_as_is() {
        let prompt = build("grok", &Context::default()).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&prompt).unwrap(),
            json!({"system": null, "conversation": [], "instruction": INSTRUCTION})
        );
    }
}
