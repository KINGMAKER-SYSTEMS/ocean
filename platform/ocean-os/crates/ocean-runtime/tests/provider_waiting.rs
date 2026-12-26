//! `ProviderWaiting` fires for both local-route waits and never for cloud routes.

use std::time::Duration;

use async_trait::async_trait;
use futures::stream;
use ocean_protocol::{
    AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Content, Context,
    Message, Model, Provider, StopReason, StreamOptions, Usage,
};
use ocean_runtime::types::{AgentConfig, AgentEvent, WaitPhase};
use tokio::sync::mpsc;

/// Slow to open (the gate wait), then slow to send its first event.
struct SlowProvider;

#[async_trait]
impl Provider for SlowProvider {
    async fn stream(
        &self,
        _model: &Model,
        _context: &Context,
        _options: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let message = AssistantMessage {
            content: vec![Content::text("ok")],
            api: "mock".into(),
            provider: "mock".into(),
            model: "mock".into(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            native_run: None,
            timestamp: 0,
        };
        let done = AssistantMessageEvent::Done {
            reason: StopReason::Stop,
            message,
        };
        let late = async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            Ok(done)
        };
        Ok(Box::pin(stream::once(late)))
    }
}

async fn waits_for(provider: &str) -> Vec<AgentEvent> {
    let mut model = Model::openai_gpt_4o_mini();
    model.provider = provider.into();
    model.base_url = "http://127.0.0.1:9".into();
    let cfg = AgentConfig::new(model, "test")
        .with_session_id("waiting")
        .with_provider(std::sync::Arc::new(SlowProvider));
    let (tx, mut rx) = mpsc::unbounded_channel();
    ocean_runtime::run_agent(&cfg, Message::user_text("hi"), Some(tx))
        .await
        .expect("turn completes");
    let mut waiting = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if matches!(event, AgentEvent::ProviderWaiting { .. }) {
            waiting.push(event);
        }
    }
    waiting
}

#[tokio::test]
async fn local_route_announces_gate_and_first_token_waits() {
    let phases: Vec<WaitPhase> = waits_for("ollama")
        .await
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::ProviderWaiting {
                phase, session_id, ..
            } => {
                assert_eq!(session_id.as_deref(), Some("waiting"));
                Some(phase)
            }
            _ => None,
        })
        .collect();
    assert_eq!(phases, [WaitPhase::Gate, WaitPhase::FirstToken]);
}

#[tokio::test]
async fn cloud_route_never_announces_a_wait() {
    assert!(waits_for("openai").await.is_empty());
}
