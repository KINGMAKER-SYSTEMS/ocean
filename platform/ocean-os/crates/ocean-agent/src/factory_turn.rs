//! A bounded, unhosted text-only provider turn. This is not a coding worker,
//! a checkout isolation boundary, or a dispatch readiness signal.
use crate::{factory_credential::FactoryCredential, factory_prompt::FactoryInstructions};
use futures::StreamExt;
use ocean_protocol::{
    AssistantMessageEvent, Content, Context, Message, StopReason, StreamOptions, ToolChoice,
};
use std::time::Duration;

const MAX_PROMPT: usize = 64 * 1024;
const MAX_INSTRUCTIONS: usize = 96 * 1024;
const MAX_RESPONSE: usize = 1024 * 1024;
const MAX_TEXT: usize = 16 * 1024;

/// A started request that cannot be proven complete must never be replayed.
#[derive(Debug, PartialEq, Eq)]
pub enum FactoryTextOutcome {
    Complete(String),
    InvalidInput,
    Uncertain,
}

/// Performs exactly one text-only provider request using an explicit credential.
/// The caller must authorize the room/model and obtain immutable, verified
/// checkout instructions separately. There is no ambient agent, hooks, tools,
/// checkout execution, fallback provider, or retry in this path.
pub async fn run_text_turn(
    credential: FactoryCredential,
    instructions: &FactoryInstructions,
    prompt: &str,
) -> FactoryTextOutcome {
    let instruction_len = instructions
        .agents
        .as_deref()
        .map_or(0, str::len)
        .saturating_add(instructions.claude.as_deref().map_or(0, str::len));
    if prompt.is_empty() || prompt.len() > MAX_PROMPT || instruction_len > MAX_INSTRUCTIONS {
        return FactoryTextOutcome::InvalidInput;
    }
    let (model, secret, auth, account) = credential.into_parts();
    let mut system =
        String::from("Answer the request as text. You have no tools or filesystem access.\n");
    for (label, text) in [
        ("AGENTS.md", &instructions.agents),
        ("CLAUDE.md", &instructions.claude),
    ] {
        if let Some(text) = text {
            system.push_str("\nCheckout instructions: ");
            system.push_str(label);
            system.push('\n');
            system.push_str(text);
            system.push('\n');
        }
    }
    let context = Context {
        system_prompt: Some(system),
        messages: vec![Message::user_text(prompt)],
        tool_choice: ToolChoice::None,
        ..Default::default()
    };
    let mut options = StreamOptions {
        single_attempt: true,
        response_byte_limit: Some(MAX_RESPONSE),
        redact_provider_errors: true,
        suppress_prompt_capture: true,
        require_terminal_response: true,
        api_key: Some(secret),
        auth,
        max_tokens: Some(model.max_tokens.min(2048)),
        ..Default::default()
    };
    if let Some(account) = account {
        options.headers.insert("chatgpt-account-id".into(), account);
    }
    let result = tokio::time::timeout(Duration::from_secs(120), async {
        let stream = ocean_protocol::stream_simple(&model, &context, &options)
            .await
            .map_err(|_| ())?;
        consume(stream).await
    })
    .await;
    match result {
        Ok(Ok(text))
            if !options
                .api_key
                .as_deref()
                .is_some_and(|key| text.contains(key)) =>
        {
            FactoryTextOutcome::Complete(text)
        }
        _ => FactoryTextOutcome::Uncertain,
    }
}

async fn consume<S>(stream: S) -> Result<String, ()>
where
    S: futures::Stream<Item = ocean_protocol::Result<AssistantMessageEvent>> + Unpin,
{
    futures::pin_mut!(stream);
    while let Some(event) = stream.next().await {
        match event.map_err(|_| ())? {
            AssistantMessageEvent::ToolCallStart { .. }
            | AssistantMessageEvent::ToolCallDelta { .. }
            | AssistantMessageEvent::ToolCallEnd { .. }
            | AssistantMessageEvent::Error { .. } => return Err(()),
            AssistantMessageEvent::Done {
                reason: StopReason::Stop,
                message,
            } if message.stop_reason == StopReason::Stop => {
                let mut output = String::new();
                for item in message.content {
                    match item {
                        Content::Text { text } => {
                            if output.len().saturating_add(text.len()) > MAX_TEXT {
                                return Err(());
                            }
                            output.push_str(&text);
                        }
                        Content::Thinking { .. } => {}
                        _ => return Err(()),
                    }
                }
                return if output.trim().is_empty() {
                    Err(())
                } else {
                    Ok(output)
                };
            }
            AssistantMessageEvent::Done { .. } => return Err(()),
            _ => {}
        }
    }
    Err(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_protocol::{AssistantMessage, Usage};

    fn done(content: Vec<Content>, reason: StopReason) -> AssistantMessageEvent {
        AssistantMessageEvent::Done {
            reason,
            message: AssistantMessage {
                content,
                api: "fixture".into(),
                provider: "fixture".into(),
                model: "fixture".into(),
                usage: Usage::default(),
                stop_reason: reason,
                error_message: None,
                timestamp: 0,
            },
        }
    }
    async fn collect(events: Vec<AssistantMessageEvent>) -> Result<String, ()> {
        consume(futures::stream::iter(events.into_iter().map(Ok))).await
    }
    #[tokio::test]
    async fn accepts_only_bounded_complete_text_without_tool_calls() {
        assert_eq!(
            collect(vec![done(vec![Content::text("answer")], StopReason::Stop)]).await,
            Ok("answer".into())
        );
        assert!(collect(vec![]).await.is_err());
        assert!(collect(vec![done(
            vec![Content::text("x".repeat(MAX_TEXT + 1))],
            StopReason::Stop
        )])
        .await
        .is_err());
        assert!(collect(vec![done(
            vec![Content::text("partial")],
            StopReason::Length
        )])
        .await
        .is_err());
        assert!(collect(vec![
            AssistantMessageEvent::ToolCallStart {
                content_index: 0,
                id: "id".into(),
                name: "run".into()
            },
            done(vec![Content::text("answer")], StopReason::Stop)
        ])
        .await
        .is_err());
    }
}
