//! What a chat says about whether Ocean may go on with it by itself.

use ocean_core::{DurableSessionTurn, RequestId, SessionId};

use crate::{session, AgentRuntime, SessionOperationLease};

/// A chat at rest. Another turn goes on with the settings of its last one.
#[derive(Debug, Clone, PartialEq)]
pub struct RestingChat {
    pub client_type: Option<String>,
    /// Whether it stays on its owner's own computers.
    pub local_only: bool,
    pub turn: DurableSessionTurn,
    /// Where that turn worked.
    pub cwd: String,
}

impl AgentRuntime {
    /// Whether this turn, the last one of its chat, was a wake.
    pub fn was_wake(&self, session: SessionId, turn: RequestId) -> bool {
        let session = session::load_resumable(&self.config_dir, session);
        let last = session
            .ok()
            .flatten()
            .and_then(|session| session.durable_turn);
        last.is_some_and(|last| last.request_id == turn && last.is_wake())
    }

    /// How many wakes in a row this chat has had, without a word from anybody.
    pub fn wakes_in_a_row(&self, session: SessionId) -> anyhow::Result<u32> {
        let session = session::load_resumable(&self.config_dir, session)?;
        let last = session.and_then(|session| session.durable_turn);
        Ok(last.map_or(0, |last| last.wakes))
    }

    /// `None` when there is no such chat, or when it never had a turn. The caller holds
    /// its lease, so no turn runs.
    pub fn resting_chat(
        &self,
        lease: &SessionOperationLease,
    ) -> anyhow::Result<Option<RestingChat>> {
        let session = session::load_resumable(&self.config_dir, lease.id)?;
        Ok(session.and_then(|session| {
            let local_only = session.stays_local();
            let turn = session.durable_turn?;
            let cwd = turn.cwd.clone().or(session.cwd).or(session.workspace_root);
            Some(RestingChat {
                client_type: session.client_type,
                local_only,
                cwd: cwd?,
                turn,
            })
        }))
    }
}
