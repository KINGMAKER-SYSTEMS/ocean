//! What a tool prints reaches the event channel while it runs, in few small pieces,
//! and never instead of its result.
#![cfg(unix)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ocean_protocol::{
    AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Content, Context,
    Message, Model, Provider, StopReason, StreamOptions, Usage,
};
use ocean_runtime::capability::SpillingTool;
use ocean_runtime::tools::bash::BashTool;
use ocean_runtime::types::ToolExecutionResult;
use ocean_runtime::{
    AgentConfig, AgentEvent, AgentTool, AgentToolResult, ArtifactStore, Concurrency, ToolProgress,
};
use serde_json::{json, Value};

/// Gives one prepared answer per round.
struct Script(Mutex<VecDeque<(Vec<Content>, StopReason)>>);

#[async_trait]
impl Provider for Script {
    async fn stream(
        &self,
        _: &Model,
        _: &Context,
        _: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let (content, reason) = self.0.lock().unwrap().pop_front().unwrap();
        let message = AssistantMessage {
            content,
            api: "mock".into(),
            provider: "mock".into(),
            model: "mock".into(),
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

/// The events of a turn that calls `tool` once with each of `calls`, and when each
/// one came.
async fn events_of(tool: Arc<dyn AgentTool>, calls: Vec<Value>) -> Vec<(Instant, AgentEvent)> {
    let calls = calls.into_iter().enumerate().map(|(i, arguments)| {
        let (id, name) = (format!("call-{i}"), tool.name().to_owned());
        Content::ToolCall {
            id,
            name,
            arguments,
            thought_signature: None,
        }
    });
    let script = Script(Mutex::new(VecDeque::from([
        (calls.collect(), StopReason::ToolUse),
        (vec![Content::text("done")], StopReason::Stop),
    ])));
    let config = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test")
        .with_session_id("live")
        .with_provider(Arc::new(script))
        .with_tools(vec![tool]);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let run = tokio::spawn(async move {
        ocean_runtime::run_agent(&config, Message::user_text("go"), Some(tx)).await
    });
    let mut events = Vec::new();
    while let Some(event) = rx.recv().await {
        events.push((Instant::now(), event));
    }
    run.await.unwrap().unwrap();
    events
}

/// The pieces of one call, and its result. Fails if a piece comes after the result.
fn output_of(events: &[(Instant, AgentEvent)], id: &str) -> (Vec<(Instant, u64, String)>, String) {
    let mut pieces = Vec::new();
    let mut result = None;
    for (at, event) in events {
        match event {
            AgentEvent::ToolOutput {
                session_id,
                tool_call_id,
                offset,
                chunk,
            } if tool_call_id == id => {
                assert_eq!(session_id.as_deref(), Some("live"));
                assert!(result.is_none(), "a piece after the result: {chunk}");
                pieces.push((*at, *offset, chunk.clone()));
            }
            AgentEvent::ToolExecutionEnd {
                tool_call_id,
                content,
                ..
            } if tool_call_id == id => {
                result = content[0].as_text().map(str::to_owned);
            }
            _ => {}
        }
    }
    (pieces, result.unwrap())
}

#[tokio::test]
async fn a_line_arrives_while_the_command_still_runs() {
    let store = Arc::new(Mutex::new(ArtifactStore::default()));
    let tool = SpillingTool::new(Arc::new(BashTool::new()), store);
    let args = json!({"command": "echo a; sleep 1; echo b"});
    let events = events_of(Arc::new(tool), vec![args]).await;
    let (pieces, result) = output_of(&events, "call-0");
    let (first_at, offset, text) = &pieces[0];
    assert_eq!((*offset, text.as_str()), (0, "a\n"));
    let end = events.iter().find_map(|(at, event)| {
        matches!(event, AgentEvent::ToolExecutionEnd { .. }).then_some(*at)
    });
    let ahead = end.unwrap() - *first_at;
    assert!(ahead > Duration::from_millis(500), "only {ahead:?} ahead");
    assert_eq!(result, "a\nb\n\n[exit 0]");
}

#[tokio::test]
async fn much_output_gives_few_small_pieces() {
    let start = Instant::now();
    let args = json!({"command": "yes | head -c 50000000"});
    let events = events_of(Arc::new(BashTool::new()), vec![args]).await;
    let most = 2 + start.elapsed().as_millis() / 250;
    let (pieces, result) = output_of(&events, "call-0");
    assert!(
        (1..=most).contains(&(pieces.len() as u128)),
        "{}",
        pieces.len()
    );
    for (_, _, piece) in pieces {
        assert!(piece.len() <= 8 * 1024, "{}", piece.len());
        assert!(piece.starts_with("[… ") && piece.ends_with("\ny\n"));
    }
    assert!(result.ends_with("[exit 0]"));
}

/// Prints its name twice, with a pause that lets the first one out.
struct Talker;

#[async_trait]
impl AgentTool for Talker {
    fn name(&self) -> &str {
        "talker"
    }
    fn description(&self) -> &str {
        "fixture"
    }
    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }
    fn concurrency(&self) -> Concurrency {
        Concurrency::Shared
    }
    async fn execute(&self, _: &str, _: Value) -> Result<AgentToolResult, String> {
        unreachable!("the loop reports");
    }
    async fn execute_reporting(
        &self,
        _: &str,
        args: Value,
        mut progress: ToolProgress,
    ) -> Result<ToolExecutionResult, String> {
        let name = args["name"].as_str().unwrap();
        for _ in 0..2 {
            progress.output(name.as_bytes());
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        Ok(ToolExecutionResult::plain(AgentToolResult::text("said")))
    }
}

#[tokio::test]
async fn calls_side_by_side_keep_their_own_output() {
    let calls = vec![json!({"name": "left"}), json!({"name": "right"})];
    let events = events_of(Arc::new(Talker), calls).await;
    for (id, name) in [("call-0", "left"), ("call-1", "right")] {
        let (pieces, result) = output_of(&events, id);
        let pieces: Vec<_> = pieces.iter().map(|(_, at, text)| (*at, &**text)).collect();
        assert_eq!(pieces, [(0, name), (name.len() as u64, name)]);
        assert_eq!(result, "said");
    }
}
