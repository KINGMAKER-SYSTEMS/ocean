//! At-most-once consumption of durable ordering-message mention triggers.
//! This is not started by the daemon until the turn isolation boundary is ready.
use crate::{
    persistent_rooms::{dispatch_ordering_message_mentions, with_rooms},
    AppState,
};
use ocean_core::RoomKey;
use ocean_store::OrderingMessageTrigger;
use std::future::Future;

async fn consume_with<F, Fut>(
    state: &AppState,
    room: &RoomKey,
    seq: u64,
    execute: F,
) -> anyhow::Result<bool>
where
    F: FnOnce(OrderingMessageTrigger) -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    let Some(item) = with_rooms(state, |store| {
        store.claim_ordering_message_trigger(room, seq)
    })?
    else {
        return Ok(false);
    };
    // Claim commits before invoking any turn. If this future or process dies at
    // any later point the claim remains uncertain and is never auto-replayed.
    match execute(item).await {
        Ok(()) => {
            anyhow::ensure!(
                with_rooms(state, |store| store
                    .settle_ordering_message_trigger(room, seq))?,
                "trigger settlement unavailable"
            );
        }
        Err(error) => {
            anyhow::ensure!(
                with_rooms(state, |store| store
                    .hold_ordering_message_trigger(room, seq))?,
                "trigger hold unavailable"
            );
            return Err(error);
        }
    }
    Ok(true)
}

pub(crate) async fn dispatch_once(
    state: &AppState,
    room: &RoomKey,
    seq: u64,
) -> anyhow::Result<bool> {
    consume_with(state, room, seq, |item| async move {
        dispatch_ordering_message_mentions(
            state,
            room,
            &item.message,
            item.policy.as_ref(),
            &item.roster,
        )
        .await
    })
    .await
}

/// Process a bounded recovery pass. Only never-claimed items are listed;
/// claimed/held items survive restart without automatic replay.
pub(crate) async fn dispatch_pending_once(state: &AppState) -> anyhow::Result<usize> {
    let pending = with_rooms(state, |store| {
        store.pending_ordering_message_triggers_global(128)
    })?;
    let mut completed = 0;
    for (room, seq) in pending {
        match dispatch_once(state, &room, seq).await {
            Ok(true) => completed += 1,
            Ok(false) => {}
            Err(error) => tracing::warn!(%room, seq, %error, "ordering message trigger held"),
        }
    }
    Ok(completed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_core::{RoomParticipant, RoomParticipantKind};
    use ocean_store::RoomStore;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    #[tokio::test]
    async fn exact_retry_and_uncertain_dispatch_do_not_execute_twice() {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let room = RoomKey::new("shared");
        let enrollment = {
            let mut store = state.rooms.lock().unwrap();
            store
                .create(room.clone(), "Shared", None, chrono::Utc::now())
                .unwrap();
            store
                .add_participant(
                    &room,
                    RoomParticipant {
                        id: "alice".into(),
                        kind: RoomParticipantKind::Human,
                        display_name: "Alice".into(),
                    },
                    chrono::Utc::now(),
                )
                .unwrap();
            store
                .configure_room_replication(&room, "nodekey:owner", true)
                .unwrap();
            store
                .authority_enroll([9; 32], "nodekey:alice", 1, "alice")
                .unwrap()
        };
        let submit = |id: &str| {
            state
                .rooms
                .lock()
                .unwrap()
                .submit_replicated_human_message_bound(
                    &room,
                    "nodekey:alice",
                    "alice",
                    1,
                    id,
                    "hello",
                    chrono::Utc::now(),
                    &enrollment,
                )
                .unwrap()
        };
        let first = submit("first");
        assert_eq!(submit("first"), first);
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        assert!(consume_with(&state, &room, first.seq, move |_| async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .await
        .unwrap());
        assert!(!consume_with(&state, &room, first.seq, |_| async {
            panic!("settled item replayed")
        })
        .await
        .unwrap());
        assert_eq!(count.load(Ordering::SeqCst), 1);
        let uncertain = submit("second");
        assert!(consume_with(&state, &room, uncertain.seq, |_| async {
            Err(anyhow::anyhow!("uncertain"))
        })
        .await
        .is_err());
        assert_eq!(submit("second"), uncertain);
        assert!(!consume_with(&state, &room, uncertain.seq, |_| async {
            panic!("held item replayed")
        })
        .await
        .unwrap());
        let pending = submit("third");
        assert_eq!(
            state
                .rooms
                .lock()
                .unwrap()
                .pending_ordering_message_triggers_global(128)
                .unwrap(),
            vec![(room.clone(), pending.seq)]
        );
        assert_eq!(dispatch_pending_once(&state).await.unwrap(), 1);
        assert_eq!(dispatch_pending_once(&state).await.unwrap(), 0);
    }
}
