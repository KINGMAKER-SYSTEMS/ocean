//! `session_send` with a `note`: a row that tells a session something, and starts nothing.

use chrono::Utc;
use ocean_core::{RequestId, SessionId};
use ocean_store::SessionMessage;

use super::{checked_field, unreadable, SendingTurn, TaskArgs};

impl SendingTurn {
    /// Save `note` for the helper or the sender named by `session_id`. Never a task: no
    /// message is queued, so the receiver stays as it is.
    pub(super) async fn note(&self, args: TaskArgs, note: &str) -> Result<String, String> {
        let note = checked_field("note", note)?;
        if args.reply_to.is_some_and(|value| !value.trim().is_empty()) {
            return Err("`reply_to` goes with `text`, not with `note`".into());
        }
        let named = args.session_id.filter(|value| !value.trim().is_empty());
        let Some(named) = named else {
            return Err("name the `session_id` that gets the note".into());
        };
        let to = self.reachable(&named).await?;
        let (from, label) = (self.session, self.client.name);
        let now = Utc::now().timestamp_millis();
        let row = SessionMessage {
            from_label: label.to_owned(),
            from_session: Some(from),
            from_turn: Some(self.turn),
            ..SessionMessage::new(RequestId::new_v4(), Some(to), now)
        };
        let saved = self
            .state
            .session_messages
            .with_store(move |store| store.save_note(&row, to, &note));
        saved.await.map_err(unreadable)?;
        Ok(format!("Note saved for session {to}. It starts no turn."))
    }

    /// A session that this one may write to: its own helper, or whoever gave this turn its
    /// task.
    async fn reachable(&self, named: &str) -> Result<SessionId, String> {
        let unknown = || {
            format!(
                "this session has no helper and no sender with the session id {named:?}, so it \
                 cannot send a note there"
            )
        };
        let to = named.trim().parse::<SessionId>().map_err(|_| unknown())?;
        let (from, message) = (self.session, self.message.lock().await.id());
        let found = self.state.session_messages.with_store(move |store| {
            if store.task_between(from, to)?.is_some() {
                return Ok(true);
            }
            let own = message.map(|id| store.get(id.0)).transpose()?.flatten();
            Ok(own.and_then(|own| own.from_session) == Some(to))
        });
        match found.await.map_err(unreadable)? {
            true => Ok(to),
            false => Err(unknown()),
        }
    }
}
