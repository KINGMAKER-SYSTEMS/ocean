//! Which turns are recorded, and how they are taken back.

use std::path::Path;
use std::sync::Arc;

use ocean_agent_sdk::undo::{SessionChanges, UndoPlan, UndoRequest};
use ocean_core::{classify_session, PromptRequest, RequestId, SessionId, SessionKind};
use ocean_runtime::undo::{Recorder, Refusal, UndoError, UndoStore};

use crate::session::{self, Session};
use crate::{AgentRuntime, SessionOperationLease};

impl AgentRuntime {
    /// Records in `store` what turns change in their project. `None` records
    /// nothing.
    pub fn with_undo(mut self, store: Option<Arc<UndoStore>>) -> Self {
        self.undo = store;
        self
    }

    /// The recorder for the turn `req` of `session`. `prompt` is what the person
    /// wrote.
    pub(crate) fn undo_recorder(
        &self,
        session: &Session,
        req: &PromptRequest,
        prompt: &str,
    ) -> Option<Arc<Recorder>> {
        let store = self.undo.as_ref()?;
        if is_factory(session, &req.cwd) {
            return None;
        }
        let turn = req.request_id.unwrap_or_else(RequestId::new_v4);
        Some(store.recorder(session.id, turn, Path::new(&req.cwd), prompt))
    }

    /// What the turns of a session changed. `None` when there is no such session.
    pub async fn session_changes(&self, id: SessionId) -> Result<Option<SessionChanges>, Refusal> {
        let Some(session) = self.read_session(id)? else {
            return Ok(None);
        };
        let Some(store) = &self.undo else {
            let off = Some(Refusal::Off.to_string());
            let turns = Vec::new();
            return Ok(Some(SessionChanges { off, turns }));
        };
        let off = match session.cwd.as_deref() {
            Some(cwd) if is_factory(&session, cwd) => {
                Some("a factory worktree is thrown away".to_string())
            }
            Some(cwd) => store.off(Path::new(cwd)).await.map(|why| why.to_string()),
            None => None,
        };
        let turns = store.turns(id).await?;
        Ok(Some(SessionChanges { off, turns }))
    }

    /// Plans to take turns back, or carries out the plan that `request` names. The
    /// next prompt then tells the model which files changed. `None` when there is
    /// no such session.
    pub async fn undo_with_lease(
        &self,
        lease: &SessionOperationLease,
        request: &UndoRequest,
    ) -> Result<Option<UndoPlan>, Refusal> {
        let Some(mut session) = self.read_session(lease.id)? else {
            return Ok(None);
        };
        let store = self.undo.as_ref().ok_or(Refusal::Off)?;
        let Some(digest) = &request.digest else {
            return store.plan_undo(lease.id, &request.turns).await.map(Some);
        };
        let done = store.undo(lease.id, &request.turns, digest).await?;
        session.note_undone(done.files.iter().map(|file| file.path.clone()));
        if let Err(error) = session::save(&self.config_dir, &session) {
            tracing::warn!(session_id = %lease.id, %error, "the model is not told about an undo");
        }
        Ok(Some(done))
    }

    fn read_session(&self, id: SessionId) -> Result<Option<Session>, UndoError> {
        session::load_resumable(&self.config_dir, id)
            .map_err(|error| UndoError::Failed(format!("{error:#}")))
    }
}

/// A factory worktree is thrown away, so nothing is kept of it.
pub(crate) fn is_factory(session: &Session, cwd: &str) -> bool {
    classify_session(session.client_type.as_deref(), 0, cwd).kind == SessionKind::Factory
}
