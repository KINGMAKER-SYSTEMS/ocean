//! Advice for the model that depends on what the tools of a round did.

use std::time::Duration;

use async_trait::async_trait;
use ocean_protocol::Message;

use crate::agent_loop::cancelled;
use crate::context_checkpoint::ContextHistory;
use crate::types::AgentConfig;

/// Adds to the runtime note that follows a round's tool results.
#[async_trait]
pub trait RoundListener: Send + Sync {
    /// `history` is what the model can still see, the round's results last.
    /// Earlier notes are in it, so a listener that reads there what it has said
    /// needs no memory of its own, and repeats nothing after a restart.
    async fn note(&self, history: &[Message]) -> Option<String>;
}

/// One that takes longer is left out of this round's note and asked again after
/// the next round.
const WAIT: Duration = Duration::from_secs(2);

/// Asks every listener at once. A stopped turn does not wait for them.
pub(crate) async fn notes(
    config: &AgentConfig,
    context: &ContextHistory,
    messages: &[Message],
) -> Vec<String> {
    if config.listeners.is_empty() {
        return Vec::new();
    }
    let projected = context.has_projection().then(|| context.project(messages));
    let history = projected.as_deref().unwrap_or(messages);
    let asked = config
        .listeners
        .iter()
        .map(|listener| tokio::time::timeout(WAIT, listener.note(history)));
    tokio::select! {
        biased;
        () = cancelled(config) => Vec::new(),
        notes = futures::future::join_all(asked) => {
            notes.into_iter().filter_map(|note| note.ok().flatten()).collect()
        }
    }
}
