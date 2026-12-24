//! Which turns are recorded, so that they can be taken back.

use std::path::Path;
use std::sync::Arc;

use ocean_core::{classify_session, PromptRequest, RequestId, SessionKind};
use ocean_runtime::undo::{Recorder, UndoStore};

use crate::session::Session;
use crate::AgentRuntime;

impl AgentRuntime {
    /// Records in `store` what turns change in their project. `None` records
    /// nothing.
    pub fn with_undo(mut self, store: Option<Arc<UndoStore>>) -> Self {
        self.undo = store;
        self
    }

    /// The recorder for the turn `req` of `session`. A factory worktree is
    /// thrown away, so nothing is kept of it.
    pub(crate) fn undo_recorder(
        &self,
        session: &Session,
        req: &PromptRequest,
    ) -> Option<Arc<Recorder>> {
        let store = self.undo.as_ref()?;
        let kind = classify_session(session.client_type.as_deref(), 0, &req.cwd).kind;
        if kind == SessionKind::Factory {
            return None;
        }
        let turn = req.request_id.unwrap_or_else(RequestId::new_v4);
        Some(store.recorder(session.id, turn, Path::new(&req.cwd)))
    }
}
