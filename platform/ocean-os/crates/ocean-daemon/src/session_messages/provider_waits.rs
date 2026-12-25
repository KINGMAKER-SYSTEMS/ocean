//! The rows of messages that wait for a provider. `provider_wait.rs` decides about
//! them.

use super::*;

impl SessionMessages {
    /// The rows that wait, with their requests.
    pub(crate) async fn provider_waits(&self) -> anyhow::Result<Vec<SessionMessage>> {
        self.with_store(|store| store.provider_waits()).await
    }

    /// The one with this id, or whose last turn has it.
    pub(crate) async fn provider_wait(
        &self,
        id: RequestId,
    ) -> anyhow::Result<Option<SessionMessage>> {
        let rows = self.provider_waits().await?;
        let mut rows = rows.into_iter();
        Ok(rows.find(|row| row.id == id || row.turn_id == id))
    }

    /// [`Self::provider_wait`], with the right to change it: its next turn does not
    /// begin meanwhile.
    pub(crate) async fn claim_provider_wait(
        &self,
        id: RequestId,
    ) -> anyhow::Result<Option<(SessionMessage, OwnedMutexGuard<()>)>> {
        let Some(row) = self.provider_wait(id).await? else {
            return Ok(None);
        };
        let admission = self.admission(AgentTurnId(row.id)).await;
        let row = self.provider_wait(row.id).await?;
        Ok(row.map(|row| (row, admission)))
    }

    pub(crate) async fn row(&self, id: RequestId) -> anyhow::Result<Option<SessionMessage>> {
        self.with_store(move |store| store.get(id)).await
    }

    /// The deadline that a message came with, while its turn runs.
    pub(crate) async fn deadline(&self, id: RequestId) -> anyhow::Result<Option<i64>> {
        Ok(self.row(id).await?.and_then(|row| row.deadline_ms))
    }

    /// Save that the turn of this row has ended and that its message waits. False
    /// when that is not saved or the message was asked to stop.
    pub(crate) async fn wait_for_provider(
        &self,
        row: SessionMessage,
        message: Option<&mut RunningMessage>,
    ) -> bool {
        let id = row.id;
        let waits = self.with_store(move |store| store.wait_for_provider(&row));
        let waits = waits.await.unwrap_or_else(|error| {
            tracing::warn!(message_id = %id, %error, "could not save that a message waits");
            false
        });
        if waits {
            if let Some(message) = message {
                message.settled = true;
            }
            self.news.notify_one();
        }
        waits
    }

    pub(crate) async fn change_wait(
        &self,
        id: RequestId,
        body: String,
        not_before_ms: i64,
    ) -> anyhow::Result<bool> {
        let changed = self.with_store(move |store| store.change_wait(id, &body, not_before_ms));
        let changed = changed.await?;
        self.changed.notify_waiters();
        self.news.notify_one();
        Ok(changed)
    }

    /// Stop the message that waits under this id, with all beneath it but its jobs: they
    /// go on when a person stops a turn. False when none does.
    pub(crate) async fn stop_wait(self: &Arc<Self>, id: RequestId) -> bool {
        let row = self.provider_wait(id).await.unwrap_or_else(|error| {
            tracing::warn!(request_id = %id, %error, "could not look up a waiting turn");
            None
        });
        match row {
            Some(row) => self.try_stop(StopMessages::SessionOf(row.id)).await,
            None => false,
        }
    }

    /// The session goes on without what waits in it.
    pub(crate) async fn replace_wait(self: &Arc<Self>, session_id: SessionId) {
        let messages = Arc::clone(self);
        let now = Utc::now().timestamp_millis();
        let replaced = self.with_store(move |store| {
            // Every turn comes here, and most need not wait for the write lock.
            let in_chat = |row: &SessionMessage| row.to_session == Some(session_id);
            if !store.provider_waits()?.iter().any(in_chat) {
                return Ok(());
            }
            let replaced = store.replace_wait(session_id, now)?;
            messages.pass_on(&replaced);
            Ok(())
        });
        if let Err(error) = replaced.await {
            // It ends when its time comes, because the chat has a newer turn.
            tracing::warn!(%session_id, %error, "could not end a waiting message");
        }
    }

    /// The right to give a waiting message its next turn, or how the message ends:
    /// it goes on only where its last turn stopped.
    pub(super) async fn claim_wait(
        self: &Arc<Self>,
        row: &SessionMessage,
        saved: &SavedRequest,
        runtime: &Arc<AgentRuntime>,
        admission: OwnedMutexGuard<()>,
    ) -> Result<MessageClaim, Outcome> {
        let session_id = row.to_session.unwrap_or_default();
        let runtime = Arc::clone(runtime);
        let session =
            tokio::task::spawn_blocking(move || runtime.session_detail_optional(session_id));
        let session = match session.await.map_err(anyhow::Error::from) {
            Ok(Ok(session)) => session,
            Ok(Err(error)) | Err(error) => {
                tracing::warn!(message_id = %row.id, %error, "session of a waiting message is unreadable");
                return Err(Outcome::interrupted(UNKNOWN_OUTCOME));
            }
        };
        let last = session.and_then(|session| session.durable_turn);
        let replaced = Outcome::ended(SessionMessageState::Cancelled, SessionMessage::REPLACED);
        let last = last.filter(|turn| turn.request_id == row.turn_id);
        let last = last.ok_or(replaced)?;
        let restarted = saved.wait.as_ref().is_some_and(Wait::is_restarted);
        Ok(MessageClaim {
            messages: Arc::clone(self),
            id: AgentTurnId(row.id),
            turn_id: AgentTurnId::new_v4(),
            start: Start::GoesOn {
                after: last.accepted_user_boundary,
                resume: goes_on(&saved.request) && !restarted,
            },
            tools: saved.tools.clone(),
            local_only: saved.local_only,
            wait: saved.wait.clone(),
            unattended: saved.request.on_restart.is_some(),
            _admission: admission,
        })
    }
}

impl MessageClaim {
    /// Where the request ends with which this turn goes on, after a wait.
    pub(crate) fn goes_on_after(&self) -> Option<usize> {
        match self.start {
            Start::GoesOn { after, .. } => after,
            _ => None,
        }
    }

    /// What is saved about the last wait of the message.
    pub(crate) fn wait(&self) -> Option<&Wait> {
        self.wait.as_ref()
    }

    pub(crate) fn saved_tools(&self) -> Option<Vec<String>> {
        self.tools.clone()
    }

    /// Whether this turn is the one that a restart may resume.
    pub(crate) fn is_restarted(&self) -> bool {
        matches!(self.start, Start::Resumed)
    }
}
