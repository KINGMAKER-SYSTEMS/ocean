//! A local server can load its model again in the middle of a turn, with less room for
//! the history than before. Ollama then cuts the request in silence, and other servers
//! refuse it. So the window is asked for again before every round. A round that no
//! longer fits is not sent: the turn fits its history to the new window and asks that
//! round once more.

use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use ocean_protocol::{
    out_of_room, stream_simple, AssistantMessageEventStream, Context, Error, Model, Provider,
    Result, StreamOptions, WindowLookup,
};
use ocean_providers::{is_local_selection, ProviderEnv};
use ocean_runtime::AgentError;

use super::{RuntimeState, TurnFailure};

/// Asks a local server for its window before each round after the first, for which
/// the turn has just done it.
pub(crate) struct WatchedWindow {
    state: RuntimeState,
    env: ProviderEnv,
    asked: AtomicBool,
}

impl WatchedWindow {
    pub(crate) fn of(state: &RuntimeState, env: ProviderEnv) -> Option<Self> {
        is_local_selection(&state.provider_config.selection).then(|| Self {
            state: state.clone(),
            env,
            asked: AtomicBool::new(false),
        })
    }
}

#[async_trait]
impl Provider for WatchedWindow {
    async fn stream(
        &self,
        model: &Model,
        context: &Context,
        options: &StreamOptions,
    ) -> Result<AssistantMessageEventStream> {
        if self.asked.swap(true, Ordering::Relaxed) {
            let mut now = self.state.clone();
            now.refresh_model_facts(&self.env, WindowLookup::Load).await;
            let window = now.model.context_window;
            if window < model.context_window {
                let message = format!(
                    "the server loaded {} again with a context length of {window} tokens",
                    model.id
                );
                let error = serde_json::json!({
                    "code": "context_length_exceeded",
                    "message": message,
                });
                return Err(Error::ProviderError {
                    status: 400,
                    body: serde_json::json!({ "error": error }).to_string(),
                });
            }
        }
        stream_simple(model, context, options).await
    }

    fn uses_http_transport(&self) -> bool {
        true
    }
}

/// Whether a local model has no room for the round that failed with `error`, which
/// showed nothing.
pub(crate) fn needs_refit(error: &anyhow::Error, state: &RuntimeState) -> bool {
    let turn = error.downcast_ref::<TurnFailure>();
    is_local_selection(&state.provider_config.selection)
        && turn.is_some_and(|turn| {
            let error = turn.error.downcast_ref();
            !turn.streamed_output
                && matches!(error, Some(AgentError::Provider(error)) if out_of_room(error))
        })
}
