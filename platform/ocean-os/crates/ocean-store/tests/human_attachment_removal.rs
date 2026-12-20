use chrono::Utc;
use ocean_core::{RoomKey, RoomParticipant, RoomParticipantKind};
use ocean_store::{RoomStore, RoomStoreError, SqliteRoomStore};

const ID: &str = "0123456789abcdef0123456789abcdef";

fn participant(id: &str, kind: RoomParticipantKind) -> RoomParticipant {
    RoomParticipant {
        id: id.into(),
        kind,
        display_name: id.into(),
    }
}

/// Open room with human `alice`, agent `scribe`, and one attachment uploaded by alice.
fn room_with_attachment() -> (SqliteRoomStore, RoomKey) {
    let mut store = SqliteRoomStore::open_in_memory().unwrap();
    let key = RoomKey::new("hq");
    store.create(key.clone(), "HQ", None, Utc::now()).unwrap();
    for (id, kind) in [
        ("alice", RoomParticipantKind::Human),
        ("scribe", RoomParticipantKind::Agent),
    ] {
        store
            .add_participant(&key, participant(id, kind), Utc::now())
            .unwrap();
    }
    store
        .add_attachment(
            &key,
            ID,
            "oops.png",
            "image/png",
            99,
            "aa",
            "alice",
            Utc::now(),
        )
        .unwrap();
    (store, key)
}

#[test]
fn human_remover_removes_the_attachment_and_gets_a_marker() {
    let (mut store, key) = room_with_attachment();
    let (removed, marker) = store
        .remove_human_attachment(&key, ID, "alice", Utc::now())
        .unwrap();
    assert_eq!(removed.id, ID);
    assert_eq!(removed.filename, "oops.png");
    assert!(
        marker.body.contains("alice removed attachment 'oops.png'"),
        "unexpected marker: {}",
        marker.body
    );
    assert!(store.attachment(&key, ID).unwrap().is_none());
}

#[test]
fn non_human_roster_member_is_refused_and_the_attachment_stays() {
    let (mut store, key) = room_with_attachment();
    let err = store
        .remove_human_attachment(&key, ID, "scribe", Utc::now())
        .unwrap_err();
    assert!(
        matches!(err, RoomStoreError::AttachmentActorNotHuman { .. }),
        "got {err:?}"
    );
    assert!(store.attachment(&key, ID).unwrap().is_some());
}

#[test]
fn remover_outside_the_roster_is_refused_and_the_attachment_stays() {
    let (mut store, key) = room_with_attachment();
    let err = store
        .remove_human_attachment(&key, ID, "mallory", Utc::now())
        .unwrap_err();
    assert!(
        matches!(err, RoomStoreError::AttachmentUploaderNotInRoster { .. }),
        "got {err:?}"
    );
    assert!(store.attachment(&key, ID).unwrap().is_some());
}

#[test]
fn unknown_attachment_id_is_refused() {
    let (mut store, key) = room_with_attachment();
    let err = store
        .remove_human_attachment(
            &key,
            "ffffffffffffffffffffffffffffffff",
            "alice",
            Utc::now(),
        )
        .unwrap_err();
    assert!(
        matches!(err, RoomStoreError::UnknownAttachment { .. }),
        "got {err:?}"
    );
    assert!(store.attachment(&key, ID).unwrap().is_some());
}

#[test]
fn closed_room_is_refused_as_unknown() {
    let (mut store, key) = room_with_attachment();
    store.close(&key).unwrap();
    let err = store
        .remove_human_attachment(&key, ID, "alice", Utc::now())
        .unwrap_err();
    assert!(matches!(err, RoomStoreError::UnknownRoom(_)), "got {err:?}");
}
