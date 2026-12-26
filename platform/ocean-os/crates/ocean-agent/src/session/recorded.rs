//! A saved chat as the turns it was made of, for [`crate::turn_replay`].

use ocean_core::{classify_session, SessionKind};
use ocean_protocol::ToolResultMessage;

use super::*;

pub struct RecordedChat {
    pub id: SessionId,
    pub updated_ms: i64,
    pub kind: SessionKind,
    pub client: Option<String>,
    /// The model, as a request names it.
    pub route: String,
    /// Whether the file has every message of the chat.
    pub is_whole: bool,
    pub turns: Vec<RecordedTurn>,
}

pub struct RecordedTurn {
    /// What was asked, without what Ocean writes before it.
    pub prompt: String,
    pub images: Vec<PromptImage>,
    pub replies: Vec<RecordedReply>,
}

pub struct RecordedReply {
    pub message: AssistantMessage,
    pub results: Vec<ToolResultMessage>,
    /// What came in while its tools ran.
    pub steered: Vec<String>,
}

impl RecordedChat {
    pub fn read(file: &Path) -> anyhow::Result<Self> {
        let mut session = read_session(file)?;
        let folder = session.cwd.as_ref().or(session.workspace_root.as_ref());
        let grouping = classify_session(
            session.client_type.as_deref(),
            count_real_user_messages(&session.messages),
            folder.map_or("", String::as_str),
        );
        Ok(Self {
            id: session.id,
            updated_ms: session.updated_ms,
            kind: grouping.kind,
            client: session.client_type.clone(),
            is_whole: !session.rows_dropped,
            turns: turns(std::mem::take(&mut session.messages)),
            route: SessionModelConfig::from_session(session).model_spec(),
        })
    }
}

fn turns(messages: Vec<Message>) -> Vec<RecordedTurn> {
    let mut turns = Vec::<RecordedTurn>::new();
    // User messages that no reply has followed yet.
    let mut said = Vec::<Vec<Content>>::new();
    for message in messages {
        // The build that plays the chat writes its own notes.
        if message.is_runtime_note() {
            continue;
        }
        let latest = turns.last_mut().and_then(|turn| turn.replies.last_mut());
        match message {
            Message::User { content, .. } => said.push(content),
            Message::ToolResult(result) => {
                if let Some(reply) = latest {
                    reply.results.push(result);
                }
            }
            Message::Assistant(message) => {
                let running = latest.filter(|reply| reply.goes_on());
                // Only the message that begins a turn has the flag of its client.
                match running.filter(|_| !said.iter().any(|content| begins_turn(content))) {
                    Some(reply) => reply.steered = said.drain(..).map(|c| text_of(&c)).collect(),
                    None if !said.is_empty() => turns.push(RecordedTurn::of(&mut said)),
                    None => {}
                }
                if let Some(turn) = turns.last_mut() {
                    turn.replies.push(RecordedReply {
                        message,
                        results: Vec::new(),
                        steered: Vec::new(),
                    });
                }
            }
        }
    }
    turns
}

impl RecordedTurn {
    fn of(said: &mut Vec<Vec<Content>>) -> Self {
        let prompts: Vec<_> = said.iter().map(|content| prompt_of(content)).collect();
        let parts = said.drain(..).flatten();
        Self {
            prompt: prompts.join("\n\n"),
            images: parts
                .filter_map(|part| match part {
                    Content::Image { data, mime_type } => Some(PromptImage { mime_type, data }),
                    _ => None,
                })
                .collect(),
            replies: Vec::new(),
        }
    }
}

impl RecordedReply {
    /// Whether the turn had another round after this one.
    fn goes_on(&self) -> bool {
        self.message.stop_reason == StopReason::ToolUse && !self.results.is_empty()
    }
}

fn text_of(content: &[Content]) -> String {
    let texts: Vec<_> = content.iter().filter_map(Content::as_text).collect();
    texts.join("\n")
}

fn begins_turn(content: &[Content]) -> bool {
    turn_notes::from_workspace_line(&text_of(content)).is_some()
}

fn prompt_of(content: &[Content]) -> String {
    let text = text_of(content);
    turn_notes::prompt(&text)
        .or_else(|| turn_notes::from_workspace_line(&text))
        .unwrap_or(&text)
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn answer(text: &str, calls: &[&str]) -> Message {
        let call =
            |id: &&str| json!({"type": "toolCall", "id": id, "name": "read", "arguments": {}});
        let content = std::iter::once(json!({"type": "text", "text": text}));
        let stop = if calls.is_empty() { "stop" } else { "toolUse" };
        serde_json::from_value(json!({
            "role": "assistant", "api": "a", "provider": "p", "model": "m", "stop_reason": stop,
            "content": content.chain(calls.iter().map(call)).collect::<Vec<_>>(),
        }))
        .unwrap()
    }

    fn result(id: &str) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: "read".into(),
            content: vec![Content::text(format!("result of {id}"))],
            is_error: false,
            timestamp: 1,
        })
    }

    #[test]
    fn a_turn_has_what_was_asked_and_every_round_with_its_results() {
        let root = Path::new("/gone/worktree");
        let line = turn_notes::workspace_line(root, root, Some("main"), Some("abc1234"));
        let code = turn_notes::looked_up_code("1: fn gate() {}");
        let turns = turns(vec![
            Message::user_text(format!("[TUI] {code}{line}Open the gate.")),
            answer("", &["1", "2"]),
            result("1"),
            result("2"),
            Message::runtime_note("3 more rounds."),
            Message::user_text("And the door."),
            answer("", &["3"]),
            result("3"),
            // Somebody stopped it here.
            Message::user_text("A job has ended."),
            Message::user_text(format!("[TUI] {line}Go on.")),
            answer("Done.", &[]),
            // A chat from before the flags.
            Message::user_text("Thanks."),
            answer("Bye.", &[]),
            Message::user_text(format!("[TUI] {line}Nobody answered this.")),
        ]);
        let shape: Vec<_> = turns
            .iter()
            .map(|turn| {
                let rounds = turn.replies.iter();
                let rounds = rounds.map(|reply| (reply.results.len(), reply.steered.join("|")));
                (turn.prompt.as_str(), rounds.collect::<Vec<_>>())
            })
            .collect();
        assert_eq!(
            shape,
            [
                (
                    "Open the gate.",
                    vec![(2, "And the door.".into()), (1, String::new())]
                ),
                ("A job has ended.\n\nGo on.", vec![(0, String::new())]),
                ("Thanks.", vec![(0, String::new())]),
            ]
        );
    }
}
