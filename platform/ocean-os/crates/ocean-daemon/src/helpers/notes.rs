//! `session_send` with a `note`: a row that tells a session something, and starts nothing.

use chrono::Utc;
use ocean_agent_sdk::AgentTurnId;
use ocean_core::{RequestId, SessionId};
use ocean_store::{RoomStoreError, SessionMessage, SessionMessageStore};
use serde_json::{json, Value};

use super::{checked_field, unreadable, SendingTurn, TaskArgs};

impl SendingTurn {
    /// Save `note` for the session named by `session_id`: a helper, the sender, or any other
    /// that a person has allowed. Never a task: no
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
        // A session that is neither helper nor sender gets the note only because a person
        // allowed this very call: the tool asked first (`note_preview`), and a call that
        // was denied or had nobody to ask never gets here.
        let to = named
            .trim()
            .parse::<SessionId>()
            .map_err(|_| unknown(&named))?;
        if to == self.session {
            return Err("a session cannot send a note to itself".into());
        }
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

    /// What a person is shown before a note goes to a session that is neither a helper of
    /// this chat nor its sender, or `None` where the note needs no approval or the call is
    /// refused anyway when it runs. Whatever cannot be read asks.
    pub(super) fn note_preview(&self, args: &Value) -> Option<Value> {
        let args: TaskArgs = serde_json::from_value(args.clone()).ok()?;
        let given = |value: &Option<String>| value.as_deref().is_some_and(|v| !v.trim().is_empty());
        if given(&args.text) || given(&args.reply_to) {
            return None;
        }
        let note = checked_field("note", args.note.as_deref()?).ok()?;
        let named = args.session_id.as_deref()?.trim();
        let to = named
            .parse::<SessionId>()
            .ok()
            .filter(|to| *to != self.session)?;
        let from = self.session;
        let message = self.message.try_id();
        let is_related = message
            .map(|message| {
                let read = self
                    .state
                    .session_messages
                    .read_now(move |store| related(store, from, to, message));
                read.unwrap_or(false)
            })
            .unwrap_or(false);
        (!is_related).then(|| {
            json!({
                "session_id": to.to_string(),
                "note": note,
                "why": "a session that is neither a helper of this chat nor its sender gets a note only if you allow it",
            })
        })
    }
}

fn unknown(named: &str) -> String {
    format!("this session has no helper and no sender with the session id {named:?}, so it cannot send a note there")
}

/// Whether `from` sent `to` a task, or `to` sent the message that `from` works on.
fn related(
    store: &SessionMessageStore,
    from: SessionId,
    to: SessionId,
    message: Option<AgentTurnId>,
) -> Result<bool, RoomStoreError> {
    if store.task_between(from, to)?.is_some() {
        return Ok(true);
    }
    let own = message.map(|id| store.get(id.0)).transpose()?.flatten();
    Ok(own.and_then(|own| own.from_session) == Some(to))
}
