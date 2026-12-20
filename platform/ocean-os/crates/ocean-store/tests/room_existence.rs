use chrono::Utc;
use ocean_core::RoomKey;
use ocean_store::{RoomStore, SqliteRoomStore};

#[test]
fn existence_distinguishes_unknown_open_and_closed_rooms() {
    let mut store = SqliteRoomStore::open_in_memory().unwrap();
    let key = RoomKey::new("hq");

    assert!(!store.is_open(&key).unwrap());
    assert!(!store.room_exists_including_closed(&key).unwrap());

    store.create(key.clone(), "HQ", None, Utc::now()).unwrap();
    assert!(store.is_open(&key).unwrap());
    assert!(store.room_exists_including_closed(&key).unwrap());

    store.close(&key).unwrap();
    assert!(!store.is_open(&key).unwrap());
    assert!(store.room_exists_including_closed(&key).unwrap());
}

#[test]
fn room_keys_stay_sorted_by_id_across_a_close() {
    let mut store = SqliteRoomStore::open_in_memory().unwrap();
    assert!(store.room_keys_including_closed().unwrap().is_empty());

    let keys = [RoomKey::new("a"), RoomKey::new("b"), RoomKey::new("c")];
    for (key, name) in keys.iter().rev().zip(["First", "Second", "Third"]) {
        store.create(key.clone(), name, None, Utc::now()).unwrap();
    }
    assert_eq!(store.room_keys_including_closed().unwrap(), keys);

    store.close(&keys[1]).unwrap();
    assert_eq!(store.room_keys_including_closed().unwrap(), keys);
}
