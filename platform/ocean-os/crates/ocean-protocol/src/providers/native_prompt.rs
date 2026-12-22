//! Native CLI prompt assembly with automatic compaction.
//!
//! Native hosts receive the whole Ocean conversation as one JSON document and
//! cut it off at their own input limit, so a long session (the Foreman wake
//! loop) eventually loses its newest request. Before the document is sent, an
//! over-budget conversation is compacted: the latest user message and
//! everything after it stay whole, a few recent turns are kept while they fit,
//! and older messages are replaced by a short extractive summary. Messages are
//! dropped whole, never cut in the middle, and the newest message is never
//! dropped even when it alone exceeds the budget.
use crate::{session_goal, types::*, Result};
use serde_json::{json, Value};
use std::borrow::Cow;

/// Largest prompt document sent unchanged. Hosts were seen cutting at ~46 KB.
pub(super) const PROMPT_BUDGET: usize = 40_000;
/// Messages kept in full ahead of the latest user message when they fit.
const KEEP_RECENT: usize = 6;
/// Upper bound for the compaction summary text.
const SUMMARY_BUDGET: usize = 6_000;
/// Serialized envelope overhead reserved around the summary.
const ENVELOPE_RESERVE: usize = 512;
const SECTION_LINES: usize = 8;
const LINE_CHARS: usize = 240;
const INSTRUCTION: &str = "Continue this Ocean conversation. Use your native tools as needed.";

pub(super) fn build(context: &Context) -> Result<String> {
    build_with_budget(context, PROMPT_BUDGET)
}

fn render(
    system: &Option<String>,
    messages: &[Message],
    compaction: Option<Value>,
) -> Result<String> {
    let mut doc = json!({"system": system, "conversation": messages, "instruction": INSTRUCTION});
    if let Some(compaction) = compaction {
        doc["compaction"] = compaction;
    }
    Ok(serde_json::to_string(&doc)?)
}

fn build_with_budget(context: &Context, budget: usize) -> Result<String> {
    let full = render(&context.system_prompt, &context.messages, None)?;
    if full.len() <= budget {
        return Ok(full);
    }
    let messages = &context.messages;
    let latest = messages
        .iter()
        .rposition(|m| matches!(m, Message::User { .. }))
        .unwrap_or(messages.len().saturating_sub(1));
    let sizes = messages
        .iter()
        .map(|m| serde_json::to_string(m).map(|s| s.len() + 1))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let fixed =
        render(&context.system_prompt, &[], None)?.len() + SUMMARY_BUDGET + ENVELOPE_RESERVE;
    let mut start = latest.min(messages.len().saturating_sub(KEEP_RECENT));
    loop {
        // A tool result without its call is rejected by hosts; start on a turn boundary.
        while start < latest && matches!(messages[start], Message::ToolResult(_)) {
            start += 1;
        }
        let tail: usize = sizes[start..].iter().sum();
        if start >= latest || fixed + tail <= budget {
            break;
        }
        start += 1;
    }
    if start == 0 {
        return Ok(full);
    }
    // The goal is stated again in every turn's own message. Only a message sent
    // into a running turn can leave the current statement in the dropped part.
    let goal = session_goal::newest(messages)
        .filter(|&(index, block)| index < start && session_goal::is_active(block))
        .map(|(_, block)| block.trim_end());
    let compaction = json!({
        "dropped_messages": start,
        "summary": summarize(&messages[..start], goal),
    });
    render(&context.system_prompt, &messages[start..], Some(compaction))
}

fn texts(message: &Message) -> Vec<&str> {
    let content = match message {
        Message::User { content, .. } => content,
        Message::Assistant(m) => &m.content,
        Message::ToolResult(_) => return Vec::new(),
    };
    content.iter().filter_map(Content::as_text).collect()
}

fn clip(line: &str) -> String {
    if line.chars().count() <= LINE_CHARS {
        return line.to_string();
    }
    let mut out: String = line.chars().take(LINE_CHARS).collect();
    out.push('…');
    out
}

const SECTIONS: [(&str, &[&str]); 4] = [
    (
        "Config changes still in effect (with backup paths)",
        &["backup", ".bak", "config", "restore", "settings"],
    ),
    (
        "Decisions",
        &[
            "decid", "decision", "approved", "agreed", "go with", "chose",
        ],
    ),
    (
        "Open tasks",
        &[
            "todo",
            "to-do",
            "- [ ]",
            "open task",
            "next:",
            "need to",
            "follow up",
            "follow-up",
        ],
    ),
    (
        "Pending",
        &[
            "pending",
            "waiting",
            "awaiting",
            "blocked",
            "not yet",
            "still need",
        ],
    ),
];

/// `text` without its session goal block. An old block says nothing about the
/// goal now: read line by line, a finished goal looks like an open task, and the
/// frame hides the first line of the user's own request.
fn without_goal(text: &str) -> Cow<'_, str> {
    match session_goal::split(text) {
        Some((before, _, after)) => Cow::Owned([before, after].concat()),
        None => Cow::Borrowed(text),
    }
}

/// Deterministic extractive digest of the dropped messages, at most
/// `SUMMARY_BUDGET` bytes. Lines carrying a hard-failure marker are skipped.
/// `goal` is the current goal block when no kept message carries it.
fn summarize(dropped: &[Message], goal: Option<&str>) -> String {
    let mut sections: Vec<Vec<String>> = vec![Vec::new(); SECTIONS.len()];
    let mut requests: Vec<String> = Vec::new();
    for message in dropped {
        for (n, text) in texts(message).into_iter().enumerate() {
            for (i, raw) in without_goal(text).lines().enumerate() {
                let line = raw.trim();
                if line.is_empty() || line.contains("<truncated") {
                    continue;
                }
                if matches!(message, Message::User { .. }) && n == 0 && i == 0 {
                    requests.push(clip(line));
                }
                let lower = line.to_lowercase();
                if let Some(idx) = SECTIONS
                    .iter()
                    .position(|(_, keys)| keys.iter().any(|k| lower.contains(k)))
                {
                    let line = clip(line);
                    sections[idx].retain(|l| *l != line);
                    sections[idx].push(line);
                }
            }
        }
    }
    let mut out = format!(
        "{} earlier messages were dropped from this prompt to stay within the provider input limit.",
        dropped.len()
    );
    if let Some(goal) = goal {
        out.push('\n');
        out.push_str(goal);
    }
    let mut blocks: Vec<(&str, Vec<String>)> = SECTIONS
        .iter()
        .zip(sections)
        .map(|((title, _), lines)| (*title, lines))
        .collect();
    requests.dedup();
    blocks.push(("Earlier requests", requests));
    for (title, lines) in blocks {
        let keep = lines.len().saturating_sub(SECTION_LINES);
        if lines.len() == keep {
            continue;
        }
        let header = format!("\n{title}:");
        if out.len() + header.len() > SUMMARY_BUDGET {
            break;
        }
        out.push_str(&header);
        // Most recent lines win when the budget is tight.
        for line in lines[keep..].iter().rev().take(SECTION_LINES) {
            let item = format!("\n- {line}");
            if out.len() + item.len() > SUMMARY_BUDGET {
                break;
            }
            out.push_str(&item);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assistant(text: &str) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![Content::text(text)],
            api: "native".into(),
            provider: "antigravity".into(),
            model: "auto".into(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 0,
        })
    }

    fn tool_result(text: &str) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: "t1".into(),
            tool_name: "bash".into(),
            content: vec![Content::text(text)],
            is_error: false,
            timestamp: 0,
        })
    }

    fn doc(prompt: &str) -> Value {
        serde_json::from_str(prompt).unwrap()
    }

    #[test]
    fn short_sessions_are_sent_unchanged() {
        let context = Context {
            system_prompt: Some("sys".into()),
            messages: vec![
                Message::user_text("hi"),
                assistant("hello"),
                Message::user_text("go"),
            ],
            ..Default::default()
        };
        let prompt = build(&context).unwrap();
        let doc = doc(&prompt);
        assert!(doc.get("compaction").is_none());
        assert_eq!(doc["conversation"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn foreman_session_past_the_limit_keeps_the_latest_request_and_a_summary() {
        let mut messages = vec![
            Message::user_text(
                "Decision: john approved moving the wake loop to 30 minutes.\n\
                 Config changed: czar.toml edited, backup at /Users/john/.ocean/backups/czar.toml.bak-1222\n\
                 TODO: re-enable the nightly digest",
            ),
            assistant("Pending: waiting on the dispatcher restart."),
        ];
        for i in 0..80 {
            messages.push(Message::user_text(format!(
                "wake {i}: {}",
                "log line ".repeat(120)
            )));
            messages.push(assistant(&format!("ack {i}: {}", "status ".repeat(120))));
        }
        let latest = format!(
            "FINAL REQUEST start {} end-marker-9f3",
            "needs the whole thing ".repeat(200)
        );
        messages.push(Message::user_text(latest.clone()));
        let context = Context {
            system_prompt: Some("You are the Foreman.".into()),
            messages,
            ..Default::default()
        };
        assert!(
            render(&context.system_prompt, &context.messages, None)
                .unwrap()
                .len()
                > PROMPT_BUDGET * 2
        );

        let prompt = build(&context).unwrap();
        assert!(
            prompt.len() <= PROMPT_BUDGET,
            "payload is {} bytes",
            prompt.len()
        );
        assert!(!prompt.contains("<truncated"));
        let doc = doc(&prompt);
        let conversation = doc["conversation"].as_array().unwrap();
        let last = conversation.last().unwrap();
        assert_eq!(last["content"][0]["text"], latest.as_str());
        assert!(conversation.len() < context.messages.len());
        let summary = doc["compaction"]["summary"].as_str().unwrap();
        assert!(doc["compaction"]["dropped_messages"].as_u64().unwrap() > 100);
        assert!(summary.contains("/Users/john/.ocean/backups/czar.toml.bak-1222"));
        assert!(summary.contains("john approved moving the wake loop"));
        assert!(summary.contains("re-enable the nightly digest"));
        assert!(summary.contains("waiting on the dispatcher restart"));
        assert!(summary.len() <= SUMMARY_BUDGET);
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

    fn built(messages: Vec<Message>) -> Value {
        let context = Context {
            messages,
            ..Default::default()
        };
        doc(&build(&context).unwrap())
    }

    #[test]
    fn dropped_goal_blocks_leave_the_users_requests_and_no_open_task() {
        let goal = active_goal("we still need to ship the parser");
        let mut messages: Vec<Message> = (0..6)
            .map(|i| with_goal(&goal, &format!("request {i}\n{}", "x ".repeat(2_000))))
            .collect();
        messages.push(with_goal("The earlier goal has ended.", "request 6"));
        for i in 7..14 {
            messages.push(Message::user_text(format!(
                "[TUI] request {i}\n{}",
                "x ".repeat(2_000)
            )));
        }
        messages.push(Message::user_text("[TUI] latest"));

        let doc = built(messages);
        assert_eq!(doc["compaction"]["dropped_messages"], 9);
        let summary = doc["compaction"]["summary"].as_str().unwrap();
        for i in 1..9 {
            assert!(
                summary.contains(&format!("\n- [TUI] request {i}")),
                "{summary}"
            );
        }
        assert!(!summary.contains("goal"), "{summary}");
        assert!(!summary.contains("ship the parser"), "{summary}");
        assert!(!summary.contains("Open tasks"), "{summary}");
    }

    /// A message sent into a running turn carries no goal, so the turn's own
    /// message, dropped here for its size, is the only one that states it.
    #[test]
    fn a_goal_only_a_dropped_message_states_moves_to_the_summary() {
        let old = with_goal(&active_goal("the old one"), "first");
        let goal = active_goal("ship the parser");
        let turn = with_goal(&goal, &"x ".repeat(PROMPT_BUDGET));
        let steer = Message::user_text("also run the tests");

        let doc = built(vec![old.clone(), turn, assistant("working"), steer.clone()]);
        assert_eq!(doc["compaction"]["dropped_messages"], 2);
        let summary = doc["compaction"]["summary"].as_str().unwrap();
        assert!(summary.contains(&goal), "{summary}");
        assert!(!summary.contains("the old one"), "{summary}");

        // The same turn after the goal ended: nothing is presented as active.
        let ended = with_goal("The earlier goal has ended.", &"x ".repeat(PROMPT_BUDGET));
        let doc = built(vec![old, ended, assistant("working"), steer]);
        assert_eq!(doc["compaction"]["dropped_messages"], 2);
        let summary = doc["compaction"]["summary"].as_str().unwrap();
        assert!(!summary.contains("goal"), "{summary}");
    }

    #[test]
    fn an_oversized_latest_message_is_never_cut() {
        let latest = format!("{} tail-marker", "x".repeat(PROMPT_BUDGET * 2));
        let context = Context {
            messages: vec![
                Message::user_text("old"),
                assistant("older"),
                Message::user_text(latest.clone()),
            ],
            ..Default::default()
        };
        let doc = doc(&build(&context).unwrap());
        let conversation = doc["conversation"].as_array().unwrap();
        assert_eq!(conversation.len(), 1);
        assert_eq!(conversation[0]["content"][0]["text"], latest.as_str());
        assert_eq!(doc["compaction"]["dropped_messages"], 2);
    }

    #[test]
    fn kept_tail_never_starts_on_an_orphan_tool_result() {
        let mut messages = vec![Message::user_text("start")];
        for _ in 0..10 {
            messages.push(assistant(&"call ".repeat(2_000)));
            messages.push(tool_result(&"out ".repeat(2_000)));
        }
        messages.push(Message::user_text("latest"));
        messages.push(assistant("working"));
        messages.push(tool_result("done"));
        let context = Context {
            messages,
            ..Default::default()
        };
        let doc = doc(&build_with_budget(&context, 12_000).unwrap());
        let conversation = doc["conversation"].as_array().unwrap();
        assert_ne!(conversation[0]["role"], "toolResult");
        assert_eq!(conversation[0]["content"][0]["text"], "latest");
        assert_eq!(conversation.last().unwrap()["role"], "toolResult");
    }
}
