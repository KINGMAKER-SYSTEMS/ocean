//! A model for tests whose calls are written down beforehand.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::AppState;

/// The prompt of a turn that begins the script. A later turn begins it again.
pub(crate) const PROMPT: &str = "Write it down.";

/// A model that makes these calls, one after the other, and then stops.
pub(crate) struct Script {
    calls: Vec<(&'static str, Value)>,
    /// The tools that each request offered.
    pub(crate) offered: Mutex<Vec<Value>>,
}

#[async_trait]
impl ocean_protocol::Provider for Script {
    async fn stream(
        &self,
        _: &ocean_protocol::Model,
        context: &ocean_protocol::Context,
        _: &ocean_protocol::StreamOptions,
    ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
        use ocean_protocol::{AssistantMessage, AssistantMessageEvent, Content};
        use ocean_protocol::{Message, StopReason};
        self.offered.lock().unwrap().push(json!(context.tools));
        // The fake model's window is so small that older calls are left out.
        let last = context
            .messages
            .iter()
            .rev()
            .find_map(|message| match message {
                Message::User { content, .. } if json!(content).to_string().contains(PROMPT) => {
                    Some(0)
                }
                Message::ToolResult(result) => {
                    Some(result.tool_call_id.parse::<usize>().unwrap() + 1)
                }
                _ => None,
            });
        let done = last.unwrap();
        let (content, reason) = match self.calls.get(done) {
            None => (Content::text("done"), StopReason::Stop),
            Some((tool, arguments)) => (
                Content::ToolCall {
                    id: done.to_string(),
                    name: (*tool).into(),
                    arguments: arguments.clone(),
                    thought_signature: None,
                },
                StopReason::ToolUse,
            ),
        };
        let message = AssistantMessage {
            content: vec![content],
            api: "fake".into(),
            provider: "fake".into(),
            model: ocean_runtime::FAKE_TOOL_MODEL.into(),
            usage: Default::default(),
            stop_reason: reason,
            error_message: None,
            native_run: None,
            timestamp: 0,
        };
        Ok(Box::pin(futures::stream::iter([Ok(
            AssistantMessageEvent::Done { reason, message },
        )])))
    }
}

/// Every turn of `state` asks this model. Call it before its runtime is shared.
pub(crate) fn with_model(state: &mut AppState, script: &[(&'static str, Value)]) -> Arc<Script> {
    let runtime = Arc::get_mut(&mut state.runtime).expect("runtime not yet shared");
    let script = Arc::new(Script {
        calls: script.to_vec(),
        offered: Mutex::default(),
    });
    runtime.set_test_turn_provider(script.clone());
    runtime.set_model(ocean_runtime::FAKE_TOOL_MODEL).unwrap();
    script
}
