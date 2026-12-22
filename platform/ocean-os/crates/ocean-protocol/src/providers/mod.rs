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
use crate::types::{Context, Model, StreamOptions};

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
