//! What a chat says about whether Ocean may go on with it by itself.

use ocean_core::{DurableSessionTurn, RequestId, SessionId, TURN_ORIGIN_WAKE};

use crate::{session, AgentRuntime, SessionOperationLease};

/// A chat at rest. Another turn goes on with the settings of its last one.
#[derive(Debug, Clone, PartialEq)]
pub struct RestingChat {
    pub client_type: Option<String>,
    pub turn: DurableSessionTurn,
    /// Where that turn worked.
    pub cwd: String,
    /// How often Ocean woke the chat by itself since somebody last wrote to it.
    pub wakes: usize,
}

impl AgentRuntime {
    /// Whether this turn, the last one of its chat, was a wake.
    pub fn was_wake(&self, session: SessionId, turn: RequestId) -> bool {
        let session = session::load_resumable(&self.config_dir, session);
        let last = session
            .ok()
            .flatten()
            .and_then(|session| session.durable_turn);
        last.is_some_and(|last| {
            last.request_id == turn && last.origin.as_deref() == Some(TURN_ORIGIN_WAKE)
        })
    }

    /// `None` when there is no such chat, or when it never had a turn. The caller holds
    /// its lease, so no turn runs.
    pub fn resting_chat(
        &self,
        lease: &SessionOperationLease,
    ) -> anyhow::Result<Option<RestingChat>> {
        let session = session::load_resumable(&self.config_dir, lease.id)?;
        Ok(session.and_then(|session| {
            let turn = session.durable_turn?;
            let cwd = turn.cwd.clone().or(session.cwd).or(session.workspace_root);
            Some(RestingChat {
                client_type: session.client_type,
                cwd: cwd?,
                turn,
                wakes: session::wakes_in_a_row(&session.messages),
            })
        }))
    }
}

#[cfg(test)]
mod tests {
    use ocean_core::wake::MARKER;
    use ocean_protocol::Message;

    use super::*;

    #[test]
    fn a_word_from_the_person_starts_the_count_of_wakes_again() {
        let user = |text: String| Message::user_text(text);
        let wake = || user(format!("[TUI] {MARKER} Job 1 has ended.\n\nGo on."));
        let mut rows = vec![user("[TUI] build it".into())];
        assert_eq!(session::wakes_in_a_row(&rows), 0);
        for _ in 0..3 {
            rows.extend([Message::runtime_note("Job 1 ended."), wake()]);
        }
        assert_eq!(session::wakes_in_a_row(&rows), 3);
        assert_eq!(session::count_real_user_messages(&rows), 1);
        assert!(!session::is_request(&wake()));
        // Words for the running turn count as well.
        rows.push(user("how is it going?".into()));
        assert_eq!(session::wakes_in_a_row(&rows), 0);
        rows.push(wake());
        assert_eq!(session::wakes_in_a_row(&rows), 1);
    }
}
