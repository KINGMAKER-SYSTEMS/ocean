//! Chats that stay on their owner's own computers.
//!
//! A chat that starts on a local model is marked `local_only`, and so is every chat
//! of an agent or a room with that mark. A helper has the mark if the chat that sent it
//! has it, or its agent: whatever its own model is, its report goes to that chat. The
//! mark goes with each request of the chat,
//! also with those for its title, its summary and its advisor, and
//! `ocean_protocol::stream_simple` refuses one that would leave these computers. Only
//! somebody who chooses a hosted model for the chat itself takes the mark away
//! (`set_session_model`). A turn that names one does not: a client may still have it
//! from another chat. An agent and a room keep theirs until their owner changes them.

use ocean_core::SessionId;
use ocean_providers::{selection_stays_local, ModelSelection};
use ocean_runtime::types::AgentEvent;

use super::{session, AgentRuntime, PromptControl, RuntimeState};

/// The words for the owner when a turn must not run, because its model is elsewhere.
#[derive(Debug)]
pub(crate) struct WouldLeave(String);

impl WouldLeave {
    /// How such a turn ended, for programs.
    pub(crate) const STOP_REASON: &str = "local_only";
}

impl std::fmt::Display for WouldLeave {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for WouldLeave {}

impl PromptControl {
    /// The agent of this turn, its room or the chat that sends it stays on its owner's
    /// computers.
    pub fn with_local_only(mut self, local_only: bool) -> Self {
        self.local_only |= local_only;
        self
    }

    /// Whether the agent, the room or the sender of this turn keeps it here.
    #[cfg(any(test, feature = "test-observe"))]
    pub fn is_local_only(&self) -> bool {
        self.local_only
    }

    /// Whether the chat stays on its owner's computers with a turn that asked for `asked`.
    /// `session` is the chat as it was.
    pub(crate) fn stays_local(
        &self,
        session: Option<&session::Session>,
        asked: &ModelSelection,
    ) -> bool {
        let mark = session.and_then(|session| session.local_only);
        // Several people post in a room, so its own mark decides, or its agent's.
        let in_a_room = session.is_some_and(|session| session.room_session);
        let by_model = || !self.only_reads && selection_stays_local(asked);
        self.local_only || !in_a_room && mark.unwrap_or_else(by_model)
    }

    /// Decide whether the chat stays on its owner's computers from this turn on.
    /// `asked` is the model that the turn asked for, and `session` the chat as it was.
    /// An error says that the turn must not run.
    pub(crate) fn settle_local_only(
        &mut self,
        id: SessionId,
        session: Option<&session::Session>,
        asked: &ModelSelection,
        serves: &ModelSelection,
    ) -> anyhow::Result<()> {
        let mark = session.and_then(|session| session.local_only);
        let required = self.local_only;
        self.local_only = self.stays_local(session, asked);
        if self.local_only && !selection_stays_local(serves) {
            let what = if required { "agent or room" } else { "chat" };
            let model = format!("{}/{}", serves.provider.as_str(), serves.model);
            let way_out = if required {
                "Choose a model on them."
            } else {
                "Choose a model on them, or choose a hosted one to let the chat leave."
            };
            anyhow::bail!(WouldLeave(format!(
                "This {what} stays on your own computers, and {model} runs elsewhere. {way_out}"
            )));
        }
        if self.local_only != mark.unwrap_or_default() {
            if let Some(events) = &self.event_sink {
                let _ = events.send(AgentEvent::LocalOnly {
                    session_id: Some(id.to_string()),
                    local_only: self.local_only,
                });
            }
        }
        Ok(())
    }
}

impl RuntimeState {
    /// Refuse a request that has to stay on the owner's computers before anything asks
    /// the provider of this state, for a login or for its models.
    pub(crate) fn ensure_stays_local(&self, local_only: bool) -> anyhow::Result<()> {
        let selection = &self.provider_config.selection;
        anyhow::ensure!(
            !local_only || selection_stays_local(selection),
            ocean_protocol::Error::LeavesOwnComputers {
                provider: selection.provider.as_str().into(),
                model: selection.model.clone(),
            }
        );
        Ok(())
    }
}

impl AgentRuntime {
    /// Whether the chat stays on its owner's computers. One that cannot be read does.
    pub fn stays_local(&self, id: SessionId) -> bool {
        session::load_resumable(&self.config_dir, id)
            .map_or(true, |session| session.is_some_and(|it| it.stays_local()))
    }

    /// Whether requests to this model would leave its owner's own computers.
    pub fn runs_elsewhere(&self, model_spec: &str) -> bool {
        self.resolve_state_for_model(model_spec)
            .is_ok_and(|state| state.ensure_stays_local(true).is_err())
    }

    /// The mark that a chat gets when somebody chooses `model` of `provider` for it.
    /// Nothing is decided for one without a message, and an unknown model takes no
    /// mark away.
    pub(crate) fn mark_of_choice(
        &self,
        session: &session::Session,
        model: &str,
        provider: &str,
    ) -> Option<bool> {
        if session.messages.is_empty() {
            return None;
        }
        let route = format!("{provider}/{model}");
        self.resolve_state_for_model(&route)
            .map_or(session.local_only, |state| {
                Some(selection_stays_local(&state.provider_config.selection))
            })
    }
}
