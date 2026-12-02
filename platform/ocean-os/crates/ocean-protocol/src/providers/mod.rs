pub mod anthropic;
pub mod codex;
pub mod google;
pub mod native_cli;
pub mod openai;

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
/// so the round fails: the agent loop retries a 5xx-class round when nothing
/// was emitted yet, and the daemon's failover classifies it as availability.
///
/// The 502 status is a classification device (5xx ⇒ transient/availability),
/// not a status any upstream reported; the body is fixed local vocabulary and
/// never provider text.
pub(crate) fn unterminated_stream_error(provider: &str, terminal: &str) -> Error {
    Error::ProviderError {
        status: 502,
        body: format!("{provider} stream ended without its terminal frame ({terminal})"),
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
}
