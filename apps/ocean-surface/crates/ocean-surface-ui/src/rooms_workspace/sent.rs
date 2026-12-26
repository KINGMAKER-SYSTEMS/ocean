//! What was sent from a message box, until the room shows it. The box keeps the text so
//! long, and the tab keeps both: whoever leaves the page before the answer must neither
//! lose the text nor send it twice.

use serde::{Deserialize, Serialize};

use crate::daemon::{kept, new_message_id};
use crate::rooms::{OutboxItemState, Posted, RoomAccessProjection, RoomMessage, RoomOutboxItem};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct PendingRoomSend {
    /// Its `message_id`.
    pub id: String,
    pub original_draft: String,
    pub wire: String,
    pub sent_at_seq: u64,
}

/// What was sent from `place` last, if the room has not shown it yet.
pub(super) fn last_sent(place: &str) -> Option<PendingRoomSend> {
    serde_json::from_str(&kept::sent(place)).ok()
}

/// `draft` goes out from `place`. The same words as before are the same message as long
/// as the room has not shown it and they still stand in the box.
pub(super) fn send_from(place: &str, draft: String, newest_seq: u64) -> PendingRoomSend {
    kept::keep_draft(place, &draft);
    let wire = super::normalized_message_body(&draft);
    let before = last_sent(place).filter(|sent| sent.wire == wire);
    let (id, sent_at_seq) = match before {
        Some(sent) => (sent.id, sent.sent_at_seq),
        None => (new_message_id(), newest_seq),
    };
    let sent = PendingRoomSend {
        id,
        original_draft: draft,
        wire,
        sent_at_seq,
    };
    kept::keep_sent(place, &serde_json::to_string(&sent).unwrap_or_default());
    sent
}

/// The same words from `place` are another message now.
pub(super) fn forget_sent(place: &str) {
    kept::keep_sent(place, "");
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fate {
    /// Its row is there, or it waits in this Ocean to go out to the others.
    Arrived,
    /// Ocean or the others did not take it.
    Refused,
}

/// What became of a message sent to the room, or as a reply to `root_seq`. None while
/// nobody can say.
pub(super) fn fate(
    sent: &PendingRoomSend,
    root_seq: Option<u64>,
    posted: Option<Posted>,
    rows: &[RoomMessage],
    access: Option<&RoomAccessProjection>,
    me: &str,
) -> Option<Fate> {
    let has_row = rows.iter().any(|row| {
        row.seq > sent.sent_at_seq
            && row.body == sent.wire
            && row.author_id == me
            && row.thread_parent_seq == root_seq
    });
    if has_row {
        return Some(Fate::Arrived);
    }
    let is_it = |item: &&RoomOutboxItem| match posted {
        Some(Posted::Unnamed) => {
            item.state == OutboxItemState::Failed
                && item.author_member_id == me
                && item.payload["body"] == sent.wire
        }
        _ => item.client_event_id == sent.id,
    };
    let queued = access.and_then(|access| access.outbox.iter().find(is_it));
    match (queued.map(|item| item.state), posted) {
        // Ocean calls it a repeat then, but it will not go out.
        (Some(OutboxItemState::Failed), _) | (None, Some(Posted::Refused)) => Some(Fate::Refused),
        (Some(OutboxItemState::Pending), _) | (None, Some(Posted::AlreadyThere)) => {
            Some(Fate::Arrived)
        }
        (None, Some(Posted::Unnamed | Posted::Unknown) | None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rooms_workspace::test_support::test_msg;

    #[test]
    fn a_message_is_there_only_by_its_own_row() {
        let sent = PendingRoomSend {
            id: "a1".into(),
            original_draft: "yes ".into(),
            wire: "yes".into(),
            sent_at_seq: 5,
        };
        for (row, reply, to_room) in [
            (test_msg(6, "yes", Some(1)), true, false),
            (test_msg(5, "yes", Some(1)), false, false),
            (test_msg(6, "no", Some(1)), false, false),
            (test_msg(6, "yes", Some(2)), false, false),
            (test_msg(6, "yes", None), false, true),
        ] {
            let rows = [row];
            let arrived = |root, me| fate(&sent, root, None, &rows, None, me).is_some();
            assert_eq!(arrived(Some(1), "user"), reply);
            assert_eq!(arrived(None, "user"), to_room);
            assert!(!arrived(Some(1), "another"));
        }
    }

    fn shared(outbox: &[(&str, &str, &str)]) -> RoomAccessProjection {
        let item = |(id, body, state): &(&str, &str, &str)| {
            serde_json::json!({
                "client_event_id": id, "source_id": "s", "source_sequence": 1,
                "author_member_id": "user", "event_type": "message",
                "payload": { "body": body }, "state": state,
            })
        };
        let outbox: Vec<_> = outbox.iter().map(item).collect();
        serde_json::from_value(serde_json::json!({ "state": "live", "outbox": outbox })).unwrap()
    }

    #[test]
    fn a_message_that_waits_for_the_others_is_there_until_they_refuse_it() {
        let sent = send_from("shared", "hello".into(), 0);
        let id = sent.id.as_str();
        let fate =
            |outbox: &[_], posted| fate(&sent, None, posted, &[], Some(&shared(outbox)), "user");
        let (waits, failed) = ((id, "hello", "pending"), (id, "hello", "failed"));
        assert_eq!(fate(&[waits], None), Some(Fate::Arrived));
        assert_eq!(fate(&[failed], None), Some(Fate::Refused));
        // Sent again before the page knew that the others had refused it.
        let repeat = Some(Posted::AlreadyThere);
        assert_eq!(fate(&[failed], repeat), Some(Fate::Refused));
        assert_eq!(fate(&[], repeat), Some(Fate::Arrived));
        assert_eq!(fate(&[], Some(Posted::Refused)), Some(Fate::Refused));
        assert_eq!(fate(&[], Some(Posted::Unknown)), None);
    }

    #[test]
    fn an_older_message_with_the_same_words_says_nothing() {
        let sent = send_from("shared twice", "hello".into(), 0);
        let old = ("a1", "hello", "failed");
        let fate =
            |outbox: &[_], posted| fate(&sent, None, posted, &[], Some(&shared(outbox)), "user");
        for posted in [None, Some(Posted::Unknown)] {
            assert_eq!(fate(&[old], posted), None);
        }
        let both = [old, (sent.id.as_str(), "hello", "pending")];
        assert_eq!(fate(&both, None), Some(Fate::Arrived));

        // An Ocean that takes no id has given the message one of its own.
        let unnamed = Some(Posted::Unnamed);
        assert_eq!(fate(&[old], unnamed), Some(Fate::Refused));
        assert_eq!(fate(&[("a1", "hi", "failed")], unnamed), None);
        assert_eq!(fate(&[("a1", "hello", "pending")], unnamed), None);
    }

    #[test]
    fn the_same_words_are_the_same_message_until_the_room_shows_them() {
        let first = send_from("room", " hello".into(), 5);
        assert_eq!(first.wire, "hello");
        // The page was left and opened again. Others have written since.
        assert_eq!(last_sent("room").as_ref(), Some(&first));
        let again = send_from("room", "hello".into(), 9);
        assert_eq!(
            (again.id.as_str(), again.sent_at_seq),
            (first.id.as_str(), 5)
        );

        let elsewhere = send_from("room 7", "hello".into(), 9);
        assert_ne!(elsewhere.id, first.id);
        let other = send_from("room", "hello there".into(), 9);
        assert_ne!(other.id, first.id);

        forget_sent("room");
        assert_eq!(last_sent("room"), None);
        let next = send_from("room", "hello there".into(), 10);
        assert_ne!(next.id, other.id);
        assert_eq!(next.sent_at_seq, 10);
    }

    #[test]
    fn the_same_words_after_others_are_another_message() {
        let first = send_from("answers", "ok".into(), 5);
        kept::keep_draft("answers", "ok ");
        assert_eq!(last_sent("answers").as_ref(), Some(&first));
        // The person sees that it was sent and empties the box.
        kept::keep_draft("answers", "");
        assert_eq!(last_sent("answers"), None);
        kept::keep_draft("answers", "ok");
        assert_ne!(send_from("answers", "ok".into(), 90).id, first.id);
    }
}
