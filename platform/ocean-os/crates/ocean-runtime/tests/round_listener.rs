//! What round listeners say joins the runtime note of the round.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use ocean_protocol::{
    AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Content, Context,
    Message, Model, Provider, StopReason, StreamOptions, Usage,
};
use ocean_runtime::round_listener::RoundListener;
use ocean_runtime::{run_agent, AgentConfig, AgentTool, AgentToolResult};
use serde_json::{json, Value};

struct Echo;

#[async_trait]
impl AgentTool for Echo {
    fn name(&self) -> &str {
        "echo"
    }
    fn description(&self) -> &str {
        "fixture"
    }
    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }
    async fn execute(&self, _: &str, _: Value) -> Result<AgentToolResult, String> {
        Ok(AgentToolResult::text("echo"))
    }
}

/// Calls a tool in the first two rounds, then answers.
#[derive(Default)]
struct Script(Mutex<Vec<Context>>);

#[async_trait]
impl Provider for Script {
    async fn stream(
        &self,
        model: &Model,
        context: &Context,
        _: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let mut requests = self.0.lock().unwrap();
        requests.push(context.clone());
        let round = requests.len();
        let (reason, content) = match round {
            1 | 2 => {
                let call = Content::ToolCall {
                    id: format!("call-{round}"),
                    name: "echo".into(),
                    arguments: json!({ "round": round }),
                    thought_signature: None,
                };
                (StopReason::ToolUse, call)
            }
            _ => (StopReason::Stop, Content::text("done")),
        };
        let message = AssistantMessage {
            content: vec![content],
            api: model.api.clone(),
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: Usage::default(),
            stop_reason: reason,
            error_message: None,
            native_run: None,
            timestamp: 0,
        };
        let done = AssistantMessageEvent::Done { reason, message };
        Ok(Box::pin(futures::stream::iter([Ok(done)])))
    }
}

/// Says how many rows it saw, each time after `wait`.
struct Counter {
    name: &'static str,
    wait: Duration,
}

#[async_trait]
impl RoundListener for Counter {
    async fn note(&self, history: &[Message]) -> Option<String> {
        tokio::time::sleep(self.wait).await;
        Some(format!("{} saw {}", self.name, history.len()))
    }
}

#[tokio::test(start_paused = true)]
async fn listeners_share_one_note_and_a_slow_one_is_left_out() {
    let provider = Arc::<Script>::default();
    let mut config = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "system")
        .with_tools(vec![Arc::new(Echo)])
        .with_max_turns(3)
        .with_provider(provider.clone());
    for (name, seconds) in [("one", 0), ("slow", 3600), ("two", 1)] {
        let wait = Duration::from_secs(seconds);
        config.listeners.push(Arc::new(Counter { name, wait }));
    }
    let run = run_agent(&config, Message::user_text("go"), None)
        .await
        .unwrap();
    let text = |message: &Message| match message {
        Message::User { content, .. } => content[0].as_text().unwrap().to_owned(),
        _ => panic!("a note was expected"),
    };
    let notes: Vec<_> = run
        .messages
        .iter()
        .filter(|message| message.is_runtime_note())
        .map(text)
        .collect();
    // None before the first round, and the last round has only its own note.
    assert_eq!(notes[0], "[Ocean runtime: one saw 3\ntwo saw 3]");
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(!notes[1].contains("saw"), "{}", notes[1]);
    let requests = provider.0.lock().unwrap();
    assert_eq!(text(requests[1].messages.last().unwrap()), notes[0]);
}

/// The model of a compacted chat no longer sees the older notes, so a listener
/// must not take them for told.
#[tokio::test]
async fn a_listener_sees_what_the_model_sees() {
    let mut config = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "system")
        .with_tools(vec![Arc::new(Echo)])
        .with_max_turns(4)
        .with_provider(Arc::<Script>::default());
    config.listeners.push(Arc::new(Counter {
        name: "one",
        wait: Duration::ZERO,
    }));
    let answer = |text: &str| {
        Message::Assistant(AssistantMessage {
            content: vec![Content::text(text)],
            api: String::new(),
            provider: String::new(),
            model: String::new(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            native_run: None,
            timestamp: 0,
        })
    };
    let mut history = Vec::new();
    for turn in ["a", "b", "c"] {
        history.extend([Message::user_text(turn), answer(turn)]);
    }
    let rows = history.len();
    config
        .context_history
        .compact(rows, rows, |_| "a summary".into(), None, "abc");
    history.push(Message::user_text("go"));
    let run = ocean_runtime::agent_loop::run_agent_with_history(&config, history, None)
        .await
        .unwrap();
    let note = run.messages.iter().find(|row| row.is_runtime_note());
    // The summary, the request, the call and its result.
    let expected = Message::runtime_note("one saw 4");
    let content = |row: &Message| match row {
        Message::User { content, .. } => content.clone(),
        _ => unreachable!(),
    };
    assert_eq!(note.map(content), Some(content(&expected)));
}
