//! Opening a saved chat and reading back in it. The daemon says what a chat
//! holds. Only when it does not answer is the text of the chat's file shown, until
//! it does.

use ocean_agent_sdk::AgentSessionId;
use ocean_core::{SessionDetail, SessionSyncResponse, TranscriptCursor};

use super::{Action, App};
use crate::shell::{components::chat::Story, errfmt, sessions};

/// Where the rows of the open chat come from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Opening {
    #[default]
    Done,
    /// The daemon has been asked. Nothing is sent into a chat that nobody sees.
    Asked,
    /// Only the text of its file is there.
    FromFile,
}

impl App {
    /// Follow session `id` from here on. What it holds comes with the answer to
    /// [`Self::spawn_session_activity_probe`] or to a reload.
    pub(super) fn show_session(&mut self, id: AgentSessionId) {
        self.chat.load_history(Vec::new());
        self.opening = Opening::Asked;
        self.bind_session_with(id, false);
        self.see_chat(id);
    }

    /// A turn runs in the chat that opens: show what it has finished, and what
    /// happens from there on. Its end brings the rest.
    pub(super) fn install_running_session(&mut self, running: &SessionSyncResponse) {
        let Some(session) = self.session_id else {
            return;
        };
        let event = running.fence.and_then(|fence| fence.event_id);
        let (Some(window), Some(event)) = (running.window.as_deref(), event) else {
            return;
        };
        self.chat.load_history(Story::of_session(window));
        self.opening = Opening::Done;
        self.follow_after(session, event);
        // An approval that waits was drawn in the transcript that is gone now.
        self.client.refresh_permissions();
    }

    /// The daemon said that the bound session has an active operation.
    pub(super) fn wait_for_running_session(
        &mut self,
        session: AgentSessionId,
        after_busy_rejection: bool,
    ) {
        self.chat.adopt_active_turn();
        self.herdr.adopt_activity();
        self.set_notice("session is still working — input locked".into());
        let binding = self.session_binding_generation;
        self.spawn_session_activity_probe(session, binding, 1_000, after_busy_rejection, true);
    }

    /// Restart the stream of the bound session right after `event`.
    pub(super) fn follow_after(&mut self, session: AgentSessionId, event: uuid::Uuid) {
        self.stream_generation = self.stream_generation.wrapping_add(1);
        if let Some(task) = self.stream_task.take() {
            task.abort();
        }
        self.stream_task = Some(self.client.spawn_event_stream(
            session,
            self.actions_tx.clone(),
            false,
            Some(event.to_string()),
            self.session_binding_generation,
            self.stream_generation,
        ));
    }

    /// The daemon was asked, and nothing it answered could be shown.
    pub(super) fn settle_opening(&mut self) {
        if self.opening != Opening::Asked {
            return;
        }
        self.opening = Opening::FromFile;
        let file = self
            .session_id
            .and_then(|id| sessions::find_session_path(&id.to_string()));
        if let Some(file) = file {
            self.chat.load_history(sessions::load_transcript(&file));
        }
        self.client.refresh_permissions();
    }

    /// The daemon is there again.
    pub(super) fn ask_again(&mut self) {
        let Some(id) = self.session_id else { return };
        if self.opening == Opening::FromFile && !self.chat.is_busy() {
            self.opening = Opening::Asked;
            let binding = self.session_binding_generation;
            self.spawn_session_activity_probe(id, binding, 0, false, false);
        }
    }

    pub(super) fn load_older(&self, before: TranscriptCursor) {
        let Some(session_id) = self.session_id else {
            return;
        };
        let (client, tx) = (self.client.clone(), self.actions_tx.clone());
        tokio::spawn(async move {
            let result = client.session_page(session_id, before).await;
            let _ = tx.send(Action::OlderLoaded {
                session_id,
                before,
                result: result.map(Box::new),
            });
        });
    }

    pub(super) fn older_loaded(
        &mut self,
        session_id: AgentSessionId,
        before: TranscriptCursor,
        result: &Result<Box<SessionDetail>, String>,
    ) {
        if self.session_id != Some(session_id) {
            return;
        }
        let waited = self.chat.load_older(before, result.as_deref().ok());
        if let (true, Err(error)) = (waited, result) {
            let error = errfmt::humanize(error);
            self.set_notice(format!("earlier messages did not load · {error}"));
        }
    }
}
