//! Who hears what the tools of a round did, and has advice for the model.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use ocean_protocol::Message;

use crate::agent_loop::cancelled;
use crate::context_checkpoint::ContextHistory;
use crate::types::AgentConfig;

/// Hears of the files that tools write, and adds to the runtime note that follows a
/// round's tool results.
#[async_trait]
pub trait RoundListener: Send + Sync {
    /// A tool has just written the file at `path`. The tool waits for this, so it must
    /// be quick. What was read is not told here: it is in the history that [`note`]
    /// gets, also after a restart.
    ///
    /// [`note`]: Self::note
    fn wrote(&self, _path: &Path) {}

    /// `history` is what the model can still see, the round's results last.
    /// Earlier notes are in it, so a listener that reads there what it has said
    /// needs no memory of its own, and repeats nothing after a restart.
    /// A note stays in every later request of the chat, so keep it short.
    async fn note(&self, _history: &[Message]) -> Option<String> {
        None
    }
}

/// One that takes longer is left out of this round's note and asked again after
/// the next round.
const WAIT: Duration = Duration::from_secs(2);

/// Everybody who hears of written files.
pub(crate) fn hearers(config: &AgentConfig) -> Vec<Arc<dyn RoundListener>> {
    let undo = config.undo.clone().map(|undo| undo as _);
    config.listeners.iter().cloned().chain(undo).collect()
}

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

/// Keeps the paths that it hears.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Written(pub(crate) std::sync::Mutex<Vec<std::path::PathBuf>>);

#[cfg(test)]
impl RoundListener for Written {
    fn wrote(&self, path: &Path) {
        self.0.lock().unwrap().push(path.to_owned());
    }
}
