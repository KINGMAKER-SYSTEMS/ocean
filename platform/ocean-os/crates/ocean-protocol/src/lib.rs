//! `ocean-protocol` — Unified multi-provider LLM API.
//!
//! Supports Anthropic Messages, OpenAI Chat Completions, Google Gemini, and
//! any OpenAI-compatible endpoint. All providers share the same
//! `Message`/`Tool`/`AssistantMessageEvent` types so the agent loop is
//! provider-agnostic.

mod answer_shape;
pub mod call_tool;
pub mod error;
pub mod failure;
pub mod http;
mod limits;
pub mod local_context;
mod local_only;
mod login_line;
mod meter;
mod model_list;
pub mod native_run;
pub mod oauth;
pub mod pictures;
pub mod prompt_capture;
pub mod providers;
mod readiness;
pub mod retry;
pub mod session_goal;
pub mod stream;
pub mod tool_args;
pub mod types;

pub use answer_shape::AnswerShape;
pub use error::{Error, Result};
pub use failure::{Failure, FailureClass};
pub use limits::{limit_windows, window_seconds};
pub use local_context::{out_of_room, WindowLookup};
pub use meter::{Meter, MeterSink};
pub use model_list::listed_model;
pub use native_run::{NativeRun, NativeRunLog};
pub use providers::native_conversation::{NativeConversation, NativeConversationSlot};
pub use providers::{
    anthropic::AnthropicProvider, codex::CodexProvider, google::GoogleProvider, hub::HubProvider,
    openai::OpenAiProvider, Provider,
};
pub use readiness::{observe, ReadinessObservation, ReadinessObserver, ReadinessReason};
pub use stream::AssistantMessageEventStream;
pub use types::{
    is_kimi_k3, now_ms, AssistantMessage, AssistantMessageEvent, AuthMethod, Content, Context,
    DynamicToolDeclaration, Message, Model, PromptCache, StopReason, StreamOptions, ThinkingLevel,
    ThinkingLevels, Tool, ToolChoice, ToolResultMessage, Usage, RUNTIME_NOTE_PREFIX,
};

/// Entry point that mirrors `streamSimple()` in ocean-protocol TS: pick the provider
/// implementation from `model.api` and return a stream of message events.
///
/// `openai-completions` covers OpenAI and every OpenAI-compatible passthrough
/// (OpenRouter, Together, Groq, Cerebras, DeepSeek, Fireworks, xAI, etc.) —
/// just set `Model::base_url` (or `StreamOptions::base_url`) accordingly.
///
/// Instrumented as the `provider_stream` span (OCEAN-274): when called from
/// within a turn's span tree it nests under the agent-loop round, tagging the
/// provider/model/api of the call so a turn's provider hop is followable in the
/// logs. `context` and `options` are skipped — they carry the full prompt, tool
/// schemas, request headers and the api key, none of which belong in span
/// fields (no secrets in spans).
#[tracing::instrument(
    name = "provider_stream",
    skip(context, options),
    fields(provider = %model.provider, model = %model.id, api = %model.api)
)]
pub async fn stream_simple(
    model: &Model,
    context: &Context,
    options: &StreamOptions,
) -> Result<AssistantMessageEventStream> {
    local_only::check(model, options)?;
    if !context.dynamic_tool_declarations.is_empty()
        && !model.supports_dynamic_tools()
        && !model.supports_dynamic_tools_via_hub()
    {
        return Err(Error::UnsupportedProvider(format!(
            "dynamic tool declarations require a Kimi K3 route, got {}/{}",
            model.provider, model.id
        )));
    }
    let context = &*pictures::within_limits(model, context);
    let request = async {
        match model.api.as_str() {
            "native-cli" => providers::native_cli::stream(model, context, options).await,
            "anthropic-messages" => {
                AnthropicProvider::new()
                    .stream(model, context, options)
                    .await
            }
            "openai-completions" => OpenAiProvider::new().stream(model, context, options).await,
            "codex-responses" | "openai-responses" => {
                CodexProvider::new().stream(model, context, options).await
            }
            "google-generative-ai" => GoogleProvider::new().stream(model, context, options).await,
            "ocean-hub" => HubProvider::new().stream(model, context, options).await,
            other => Err(Error::UnsupportedProvider(other.into())),
        }
    };
    let request = login_line::stand_in(model, options, request);
    let result = meter::measure(model, options, request).await;
    readiness::observe(model, options, result).await
}

/// The body that [`stream_simple`] sends for this request, for programs that measure
/// requests. A route that builds none, such as a native CLI, is an error.
pub fn request_body(
    model: &Model,
    context: &Context,
    options: &StreamOptions,
) -> Result<serde_json::Value> {
    let context = &*pictures::within_limits(model, context);
    match model.api.as_str() {
        "anthropic-messages" => Ok(providers::anthropic::build_body(model, context, options)),
        "openai-completions" => providers::openai::build_body(model, context, options),
        "codex-responses" | "openai-responses" => {
            Ok(providers::codex::build_body(model, context, options))
        }
        "google-generative-ai" => Ok(providers::google::build_body(model, context, options)),
        other => Err(Error::UnsupportedProvider(other.into())),
    }
}
