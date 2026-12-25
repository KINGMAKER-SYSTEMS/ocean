//! The one-line notices of a chat ([`ocean_agent_sdk::notices`]) by the saved row
//! that they stand before. A switch of model or login leaves no trace in the
//! messages, so it is saved beside them; the others follow from what is saved.

use ocean_agent_sdk::notices;
use ocean_core::SessionTranscriptEntry;
use ocean_protocol::{Content, Message};
use serde::{Deserialize, Serialize};

use super::{undone_files_in, Session};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Notice {
    row: usize,
    text: String,
}

impl Session {
    /// Save `text` as said after the newest message.
    pub(crate) fn add_notice(&mut self, text: String) {
        let row = self.messages.len();
        self.notices.push(Notice { row, text });
    }

    /// What a client shows before the message at `row`.
    pub(super) fn notices_before(&self, row: usize) -> Vec<SessionTranscriptEntry> {
        let message = self.messages.get(row);
        let mut said: Vec<String> = Vec::new();
        let history = self.context_history.as_ref();
        if let Some((at, messages)) = history.and_then(|history| history.compacted_at()) {
            said.extend((at == row).then(|| notices::compacted(messages)));
        }
        let saved = self.notices.iter().filter(|notice| notice.row == row);
        said.extend(saved.map(|notice| notice.text.clone()));
        let undone = match message {
            Some(message) => undone_files_in(message).map(str::to_owned),
            // No message has told the model yet.
            None => Some(self.undone_files()).filter(|files| !files.is_empty()),
        };
        said.extend(undone.map(|files| notices::undone(&files)));
        if let Some(Message::User { content, .. }) = message {
            let note = content.first().and_then(Content::as_text);
            said.extend(note.map(notices::results).unwrap_or_default());
        }
        said.into_iter().map(entry).collect()
    }
}

fn entry(text: String) -> SessionTranscriptEntry {
    SessionTranscriptEntry {
        role: ocean_core::NOTICE_ROLE.into(),
        timestamp_ms: None,
        text,
        images: Vec::new(),
        tool_call_id: None,
        tool_name: None,
        is_error: None,
        call: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{session_window, SessionWindow};
    use ocean_core::{SessionId, NOTICE_ROLE};
    use serde_json::json;

    fn session() -> Session {
        Session::new_with_route(SessionId::new_v4(), "fake-ok".into(), "fake".into())
    }

    /// What a client shows, a notice as `(…)`.
    fn shown(session: &Session, window: SessionWindow) -> Vec<String> {
        let window = session_window(session.clone(), window);
        let entries = window.transcript.into_iter();
        entries
            .map(|entry| match entry.role.as_str() {
                NOTICE_ROLE => format!("({})", entry.text),
                _ => entry.text,
            })
            .collect()
    }

    #[test]
    fn a_notice_stays_between_the_messages_it_was_said_between() {
        let mut session = session();
        session.messages.push(Message::user_text("one"));
        session.add_notice("switched".into());
        session.messages.push(Message::user_text("two"));
        session.add_notice("at the end".into());

        let saved = serde_json::to_string(&session).unwrap();
        let session: Session = serde_json::from_str(&saved).unwrap();
        let all = SessionWindow {
            limit: Some(9),
            ..Default::default()
        };
        assert_eq!(
            shown(&session, all),
            ["one", "(switched)", "two", "(at the end)"]
        );

        // Two pages that meet show each notice once.
        let newest = SessionWindow {
            limit: Some(1),
            ..Default::default()
        };
        let start = session_window(session.clone(), newest).transcript_start;
        assert_eq!(
            shown(&session, newest),
            ["(switched)", "two", "(at the end)"]
        );
        let older = SessionWindow {
            before: start,
            ..newest
        };
        assert_eq!(shown(&session, older), ["one"]);
    }

    /// The whole record has one entry for each message, as before.
    #[test]
    fn only_a_window_has_notices() {
        let mut session = session();
        session.messages.push(Message::user_text("one"));
        session.add_notice("switched".into());
        assert_eq!(crate::session::session_detail(session).transcript.len(), 1);
    }

    #[test]
    fn jobs_and_taken_back_changes_are_one_line_each() {
        let mut session = session();
        session.messages.push(Message::runtime_note(
            "Commands have ended.\n<session_message id=\"1\" kind=\"job\" state=\"done\">\n\
             Job 3, `make`, ended: exit 0 (after 12 s).\nthe output\n</session_message>",
        ));
        session.note_undone(["a.rs".into()]);
        let note = session.next_undone_block();
        session
            .messages
            .push(Message::user_text(format!("[TUI] {note}go on")));
        session
            .messages
            .push(Message::runtime_note("3 more rounds."));
        session.note_undone(["b.rs".into()]);
        let all = SessionWindow {
            limit: Some(9),
            ..Default::default()
        };
        let lines = shown(&session, all);
        let lines: Vec<_> = lines.iter().filter(|line| !line.is_empty()).collect();
        assert_eq!(
            lines,
            [
                "(Job 3, `make`, ended: exit 0 (after 12 s).)",
                "(changes taken back or put back in \"a.rs\")",
                "go on",
                "(changes taken back or put back in \"b.rs\")",
            ]
        );
    }

    #[test]
    fn a_summary_is_named_where_it_was_made() {
        let mut session = session();
        for text in ["one", "two", "three"] {
            session.messages.push(Message::user_text(text));
        }
        let history = json!({"compaction": {
            "elided": 1, "rows": 2, "summary": Message::user_text("in short"),
        }});
        session.context_history = Some(serde_json::from_value(history).unwrap());
        let all = SessionWindow {
            limit: Some(9),
            ..Default::default()
        };
        assert_eq!(
            shown(&session, all),
            [
                "one",
                "two",
                "(context compacted, 1 messages summarized for the model)",
                "three"
            ]
        );
    }
}
