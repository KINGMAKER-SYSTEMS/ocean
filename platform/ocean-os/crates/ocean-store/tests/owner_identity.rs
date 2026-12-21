use ocean_store::{OwnerIdentity, SqliteRoomStore};

fn owner(participant_id: &str, display_name: &str) -> OwnerIdentity {
    OwnerIdentity {
        participant_id: participant_id.to_string(),
        display_name: display_name.to_string(),
    }
}

#[test]
fn replace_owner_identity_inserts_the_singleton_row_when_empty() {
    let mut store = SqliteRoomStore::open_in_memory().unwrap();
    let alice = owner("alice-1", "Alice Anderson");

    store.replace_owner_identity(&alice).unwrap();

    // The read-back must return the seeded row, not a freshly minted owner.
    assert_eq!(store.owner_identity("default").unwrap(), alice);
}

#[test]
fn replace_owner_identity_overwrites_both_fields_of_the_existing_row() {
    let mut store = SqliteRoomStore::open_in_memory().unwrap();
    store
        .replace_owner_identity(&owner("alice-1", "Alice Anderson"))
        .unwrap();

    let bob = owner("bob-2", "Bob Brown");
    store.replace_owner_identity(&bob).unwrap();

    // Both participant_id and display_name come from the replaced row.
    assert_eq!(store.owner_identity("default").unwrap(), bob);
}
