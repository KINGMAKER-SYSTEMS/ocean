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

    /// A person cancels what waits for a provider under this id. What it has sent goes on,
    /// and the chat rests until somebody writes to it. The same again changes nothing.
    /// False when nothing waits so and nobody has cancelled that before.
    pub(crate) async fn stop_wait(self: &Arc<Self>, id: RequestId) -> anyhow::Result<bool> {
        let is_it = move |row: &SessionMessage| row.id == id || row.turn_id == id;
        Ok(self.end_wait(is_it, SessionMessage::CANCELLED).await?
            || self
                .with_store(move |store| store.rests_after_cancel(id))
                .await?)
    }

    /// The session goes on without what waits in it.
    pub(crate) async fn replace_wait(self: &Arc<Self>, session_id: SessionId) {
        let in_chat = move |row: &SessionMessage| row.to_session == Some(session_id);
        let replaced = self.end_wait(in_chat, SessionMessage::REPLACED);
        if let Err(error) = replaced.await {
            // It ends when its time comes, because the chat has a newer turn.
            tracing::warn!(%session_id, %error, "could not end a waiting message");
        }
    }

    async fn end_wait(
        self: &Arc<Self>,
        is_it: impl Fn(&SessionMessage) -> bool + Send + 'static,
        reason: &'static str,
    ) -> anyhow::Result<bool> {
        let messages = Arc::clone(self);
        let now = Utc::now().timestamp_millis();
        self.with_store(move |store| {
            // Every turn comes here, and most need not wait for the write lock.
            let Some(row) = store.provider_waits()?.into_iter().find(is_it) else {
                return Ok(false);
            };
            messages.pass_on(&store.end_wait(row.id, reason, now)?);
            messages.tell_all();
            Ok(true)
        })
        .await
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
        let start = Start::GoesOn {
            after: last.accepted_user_boundary,
            resume: goes_on(&saved.request) && !restarted,
        };
        Ok(MessageClaim {
            turn_id: AgentTurnId::new_v4(),
            unattended: saved.request.on_restart.is_some(),
            ..self.claim_with(AgentTurnId(row.id), start, Some(saved), admission)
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
