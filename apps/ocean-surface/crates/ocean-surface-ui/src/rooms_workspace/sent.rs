//! What was sent from a message box, until the room shows it. The box keeps the text so
//! long, and the tab keeps both: whoever leaves the page before the answer must neither
//! lose the text nor send it twice.

use serde::{Deserialize, Serialize};

use crate::daemon::{kept, new_message_id};
use crate::rooms::{OutboxItemState, RoomAccessProjection, RoomMessage};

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
/// as the room has not shown it.
pub(super) fn send_from(place: &str, draft: String, newest_seq: u64) -> PendingRoomSend {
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

/// Whether Ocean has a message sent to the room, or as a reply to `root_seq`: it is
/// among the `rows`, or waits in this Ocean to go out to the others.
pub(super) fn is_there(
    sent: &PendingRoomSend,
    root_seq: Option<u64>,
    rows: &[RoomMessage],
    access: Option<&RoomAccessProjection>,
    me: &str,
) -> bool {
    let is_queued = access.is_some_and(|access| {
        let mut outbox = access.outbox.iter();
        outbox.any(|item| item.client_event_id == sent.id && item.state == OutboxItemState::Pending)
    });
    is_queued
        || rows.iter().any(|row| {
            row.seq > sent.sent_at_seq
                && row.body == sent.wire
                && row.author_id == me
                && row.thread_parent_seq == root_seq
        })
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
            assert_eq!(is_there(&sent, Some(1), &rows, None, "user"), reply);
            assert_eq!(is_there(&sent, None, &rows, None, "user"), to_room);
            assert!(!is_there(&sent, Some(1), &rows, None, "another"));
        }
    }

    #[test]
    fn a_message_that_waits_for_the_others_is_there_until_they_refuse_it() {
        let sent = send_from("shared", "hello".into(), 0);
        let access = |state: &str, id: &str| {
            serde_json::from_value::<RoomAccessProjection>(serde_json::json!({
                "state": "live",
                "outbox": [{
                    "client_event_id": id, "source_id": "s", "source_sequence": 1,
                    "author_member_id": "user", "event_type": "room_message",
                    "payload": { "body": "hello" }, "state": state,
                }],
            }))
            .unwrap()
        };
        let there = |access| is_there(&sent, None, &[], Some(&access), "user");
        assert!(there(access("pending", &sent.id)));
        assert!(!there(access("failed", &sent.id)));
        assert!(!there(access("pending", "another")));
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
}
