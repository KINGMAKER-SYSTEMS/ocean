pub mod anthropic;
pub mod codex;
pub mod google;
pub mod hub;
pub mod native_cli;
mod native_prompt;
pub mod openai;
mod text_tool_calls;

use async_trait::async_trait;

use crate::error::{Error, Result};
use crate::stream::AssistantMessageEventStream;
use crate::types::{Context, Model, StreamOptions, ThinkingLevel};

/// A provider SSE stream that reached a clean EOF without ever delivering its
/// terminal frame (Anthropic `message_stop`, a Chat Completions `finish_reason`
/// or `[DONE]`, a Responses `response.completed`/`response.incomplete`, a
/// Gemini `finishReason`).
///
/// That shape is a transport failure — a proxy or gateway that cut the
/// connection, or a local server that exited after a flush — not a completion.
/// Historically each collector fell through to `Done` with its defaulted
/// `StopReason::Stop`, so a truncated response was persisted as a finished
/// assistant turn (`completed`) with no error and no retry. Yield this instead
/// so the runtime can retry the unfinished round.
pub(crate) fn unterminated_stream_error(provider: &str, terminal: &str) -> Error {
    Error::StreamDropped(format!(
        "{provider} stream ended without its terminal frame ({terminal})"
    ))
}

/// An id for a tool call that arrived without one. Providers pair each result
/// in the history with its call by id, so it must not repeat in a later round.
pub(crate) fn new_tool_call_id() -> String {
    format!("call_{}", uuid::Uuid::new_v4().simple())
}

/// The chat this request belongs to, for prompt-cache routing. `None` for a
/// request that nothing follows.
pub(crate) fn stable_session_id(options: &StreamOptions) -> Option<&str> {
    options.session_id.as_deref().filter(|id| !id.is_empty())
}

/// The effort for a model that takes only `low`, `high` and `max`. `Off` is
/// for one that cannot stop thinking.
pub(crate) fn three_step_effort(level: ThinkingLevel) -> &'static str {
    match level {
        ThinkingLevel::Off | ThinkingLevel::Minimal | ThinkingLevel::Low => "low",
        ThinkingLevel::Medium | ThinkingLevel::High => "high",
        ThinkingLevel::Xhigh | ThinkingLevel::Max => "max",
    }
}

/// The effort for a model that takes every step from `low` to `max`. `Off` is
/// for one that cannot stop thinking.
pub(crate) fn five_step_effort(level: ThinkingLevel) -> &'static str {
    match level {
        ThinkingLevel::Off | ThinkingLevel::Minimal | ThinkingLevel::Low => "low",
        ThinkingLevel::Medium => "medium",
        ThinkingLevel::High => "high",
        ThinkingLevel::Xhigh => "xhigh",
        ThinkingLevel::Max => "max",
    }
}

/// Generic provider interface — invoked by `stream_simple` based on `model.api`.
#[async_trait]
pub trait Provider: Send + Sync {
    async fn stream(
        &self,
        model: &Model,
        context: &Context,
        options: &StreamOptions,
    ) -> Result<AssistantMessageEventStream>;

    /// Whether this provider streams over Ocean's HTTP transport, whose byte
    /// read timeout already bounds a stall. Wrappers that delegate to
    /// [`crate::stream_simple`] return `true` so the agent loop treats them
    /// exactly like the unwrapped route.
    fn uses_http_transport(&self) -> bool {
        false
    }
}

/// Clients offer the levels that `ocean-providers` lists for a route. Each must
/// change the request: one that says nothing, or means another one, misleads.
#[cfg(test)]
pub(crate) fn assert_offered_efforts_differ(
    providers: &[&str],
    body: impl Fn(&Model, &Context, &StreamOptions) -> serde_json::Value,
) {
    let routes: Vec<_> = ocean_providers::model_routes()
        .into_iter()
        .filter(|route| providers.contains(&route.provider.as_str()))
        .collect();
    assert!(!routes.is_empty());
    for route in routes {
        let model = Model::openai_compat(route.provider, route.model_id, "", 1_000_000, 64_000);
        let sent = |reasoning| {
            let options = StreamOptions {
                reasoning,
                ..Default::default()
            };
            body(&model, &Context::default(), &options)
        };
        let mut seen = vec![sent(None)];
        for level in route.effort_levels {
            let request = sent(Some(serde_json::from_value(level.clone().into()).unwrap()));
            assert!(!seen.contains(&request), "{} at {level}", route.id);
            seen.push(request);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::unterminated_stream_error;
    use crate::error::Error;

    #[test]
    fn unterminated_stream_error_names_provider_and_missing_terminal_frame() {
        let Error::StreamDropped(message) = unterminated_stream_error("Gemini", "finishReason")
        else {
            panic!("expected Error::StreamDropped");
        };
        assert_eq!(
            message,
            "Gemini stream ended without its terminal frame (finishReason)"
        );
    }

    #[test]
    fn unterminated_stream_error_interpolates_provider_and_terminal_frame() {
        let Error::StreamDropped(message) = unterminated_stream_error("Ocean Hub", "Done/Error")
        else {
            panic!("expected Error::StreamDropped");
        };
        assert_eq!(
            message,
            "Ocean Hub stream ended without its terminal frame (Done/Error)"
        );
    }
}
