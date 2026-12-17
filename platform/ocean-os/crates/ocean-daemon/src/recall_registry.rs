use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use ocean_longhouse::{RecallOutcome, RecallVote};
use uuid::Uuid;

/// Open recall tallies keyed by the firekeeper `title_id` (OCEAN-302). Each value
/// is a pure [`ocean_longhouse::RecallVote`] counting distinct caller-supplied
/// voter UUIDs; this registry does not authenticate those identities. Held behind
/// a std `Mutex` like the other longhouse stores: every access is a quick
/// synchronous read/insert and the guard is dropped before any `await`.
pub(super) type RecallRegistryHandle = Arc<Mutex<HashMap<Uuid, RecallVote>>>;

pub(super) fn new_recall_registry() -> RecallRegistryHandle {
    Arc::new(Mutex::new(HashMap::new()))
}

/// Run a closure with the locked recall registry, recovering a poisoned lock the
/// same way the other longhouse handlers do. Synchronous: the guard drops before
/// this returns, so no `await` is held across it.
fn with_recalls<T>(
    recalls: &RecallRegistryHandle,
    f: impl FnOnce(&mut HashMap<Uuid, RecallVote>) -> T,
) -> T {
    let mut guard = match recalls.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    f(&mut guard)
}

pub(super) fn cast_recall_vote(
    recalls: &RecallRegistryHandle,
    title_id: Uuid,
    voter_id: Uuid,
    threshold: usize,
) -> RecallOutcome {
    with_recalls(recalls, |recalls| {
        let recall = recalls
            .entry(title_id)
            .or_insert_with(|| RecallVote::new(title_id, threshold));
        recall.cast(voter_id)
    })
}

pub(super) fn remove_recall_tally(recalls: &RecallRegistryHandle, title_id: Uuid) {
    with_recalls(recalls, |recalls| {
        recalls.remove(&title_id);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tally_len(recalls: &RecallRegistryHandle) -> usize {
        with_recalls(recalls, |m| m.len())
    }

    #[test]
    fn distinct_voters_reach_threshold_and_carry() {
        let recalls = new_recall_registry();
        let title = Uuid::new_v4();

        assert_eq!(
            cast_recall_vote(&recalls, title, Uuid::new_v4(), 3),
            RecallOutcome::Pending {
                votes: 1,
                threshold: 3
            }
        );
        assert_eq!(
            cast_recall_vote(&recalls, title, Uuid::new_v4(), 3),
            RecallOutcome::Pending {
                votes: 2,
                threshold: 3
            }
        );
        assert_eq!(
            cast_recall_vote(&recalls, title, Uuid::new_v4(), 3),
            RecallOutcome::Carried {
                title_id: title,
                votes: 3
            }
        );
    }

    #[test]
    fn same_voter_twice_is_not_double_counted() {
        let recalls = new_recall_registry();
        let title = Uuid::new_v4();
        let voter = Uuid::new_v4();

        let first = cast_recall_vote(&recalls, title, voter, 2);
        let second = cast_recall_vote(&recalls, title, voter, 2);
        let pending = RecallOutcome::Pending {
            votes: 1,
            threshold: 2,
        };
        assert_eq!(first, pending);
        assert_eq!(second, pending);

        // A genuinely distinct second voter is what carries it.
        assert_eq!(
            cast_recall_vote(&recalls, title, Uuid::new_v4(), 2),
            RecallOutcome::Carried {
                title_id: title,
                votes: 2
            }
        );
    }

    #[test]
    fn titles_keep_separate_tallies() {
        let recalls = new_recall_registry();
        let title_a = Uuid::new_v4();
        let title_b = Uuid::new_v4();
        let voter = Uuid::new_v4();

        assert_eq!(
            cast_recall_vote(&recalls, title_a, voter, 2),
            RecallOutcome::Pending {
                votes: 1,
                threshold: 2
            }
        );
        // The same voter on another title counts there, not against title_a.
        assert_eq!(
            cast_recall_vote(&recalls, title_b, voter, 2),
            RecallOutcome::Pending {
                votes: 1,
                threshold: 2
            }
        );
        assert_eq!(tally_len(&recalls), 2);

        assert_eq!(
            cast_recall_vote(&recalls, title_a, Uuid::new_v4(), 2),
            RecallOutcome::Carried {
                title_id: title_a,
                votes: 2
            }
        );
        // title_b is untouched by title_a carrying.
        assert_eq!(
            cast_recall_vote(&recalls, title_b, voter, 2),
            RecallOutcome::Pending {
                votes: 1,
                threshold: 2
            }
        );
    }

    #[test]
    fn remove_recall_tally_resets_title_for_next_vote() {
        let recalls = new_recall_registry();
        let title = Uuid::new_v4();
        let voter = Uuid::new_v4();

        cast_recall_vote(&recalls, title, voter, 3);
        cast_recall_vote(&recalls, title, Uuid::new_v4(), 3);
        remove_recall_tally(&recalls, title);
        assert_eq!(tally_len(&recalls), 0);

        // Starts fresh: the earlier voter counts as one vote again.
        assert_eq!(
            cast_recall_vote(&recalls, title, voter, 3),
            RecallOutcome::Pending {
                votes: 1,
                threshold: 3
            }
        );
    }

    #[test]
    fn remove_recall_tally_unknown_title_is_noop() {
        let recalls = new_recall_registry();
        let title = Uuid::new_v4();
        let other = Uuid::new_v4();

        remove_recall_tally(&recalls, other);
        assert_eq!(tally_len(&recalls), 0);

        cast_recall_vote(&recalls, title, Uuid::new_v4(), 2);
        remove_recall_tally(&recalls, other);
        assert_eq!(tally_len(&recalls), 1);
        assert_eq!(
            cast_recall_vote(&recalls, title, Uuid::new_v4(), 2),
            RecallOutcome::Carried {
                title_id: title,
                votes: 2
            }
        );
    }

    #[test]
    fn poisoned_lock_still_lets_votes_proceed() {
        let recalls = new_recall_registry();
        let title = Uuid::new_v4();

        cast_recall_vote(&recalls, title, Uuid::new_v4(), 2);

        let poisoner = Arc::clone(&recalls);
        let joined = std::thread::spawn(move || {
            let _guard = poisoner.lock().unwrap();
            panic!("poison the recall registry lock");
        })
        .join();
        assert!(joined.is_err());
        assert!(recalls.is_poisoned());

        // Existing tally survives and the next vote is counted.
        assert_eq!(
            cast_recall_vote(&recalls, title, Uuid::new_v4(), 2),
            RecallOutcome::Carried {
                title_id: title,
                votes: 2
            }
        );
        remove_recall_tally(&recalls, title);
        assert_eq!(tally_len(&recalls), 0);
    }
}
