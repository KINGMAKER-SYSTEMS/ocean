//! The one task that acts on saved messages (`session_messages.rs`).
//!
//! It lets a message go on that waited for a provider, when `provider_wait.rs` says so.
//! It wakes each idle chat that is owed results (`wakes.rs`). It starts the oldest
//! queued message of each session that has nothing else to do. All three go the way of
//! any other turn ([`agent_turn_admission`]). It tells the turns of messages that were
//! stopped, and it ends messages that are past their deadline.
//!
//! It never looks around on a timer, unless a message waits for a provider: then it
//! reads the clock every 30 seconds. It sleeps until a message was queued, was
//! stopped or has ended, until the time of the nearest deadline, start or wake, and,
//! while one of them waits for it, until a session or a turn slot is free. It never
//! sleeps longer than [`LOOK_EVERY`] toward a moment of the clock, because the timer
//! stands still while the computer sleeps: a deadline, start or wake that passed
//! meanwhile is acted on within that time after the computer wakes.
//!
//! What it does follows from the table alone, so a restart loses nothing. A person
//! who is faster takes the session, and the message goes on waiting. When
//! admission refuses a message for good, that ends it.
//!
//! [`agent_turn_admission`]: super::agent_turn_admission

use std::{future::pending, sync::Arc, time::Duration};

use chrono::Utc;
use ocean_agent::SessionOperationLease;
use ocean_agent_sdk::AgentTurnId;
use ocean_core::{RequestId, SessionId};
use ocean_store::DueMessages;
use tokio::{
    task::JoinSet,
    time::{sleep, sleep_until, Instant},
};

use super::{
    provider_wait::{self, Due},
    session_messages::{Outcome, SavedRequest, FIRST_RETRY, LAST_RETRY, LOOKUP_FAILED, NOT_SAVED},
    tell_turn_to_stop, turn_continuation,
    turn_limiter::TurnPermit,
    wakes, AppState,
};

/// What the turns that could not start wait for.
#[derive(Default)]
struct Blocked {
    slot: bool,
    session: bool,
}

/// Keeps turns from starting for a while after the table could not be used,
/// longer each time.
struct Pause {
    until: Option<Instant>,
    delay: Duration,
}

impl Pause {
    fn begin(&mut self) {
        if !self.is_over() {
            return;
        }
        self.until = Some(Instant::now() + self.delay);
        self.delay = (self.delay * 2).min(LAST_RETRY);
    }

    fn is_over(&self) -> bool {
        self.until.is_none_or(|until| until <= Instant::now())
    }

    async fn end(&mut self) {
        match self.until {
            Some(until) => sleep_until(until).await,
            None => pending().await,
        }
        self.until = None;
    }
}

/// Runs until the daemon shuts down. What still waits then is left to the next
/// one.
pub(crate) async fn run(state: AppState) {
    let shutdown = state.shutdown.clone();
    tokio::select! {
        biased;
        () = shutdown.cancelled() => {}
        () = dispatch(state) => {}
    }
}

async fn dispatch(state: AppState) {
    let messages = Arc::clone(&state.session_messages);
    let mut starts = JoinSet::new();
    let mut pause = Pause {
        until: None,
        delay: FIRST_RETRY,
    };
    loop {
        for id in messages.take_stopping() {
            tokio::spawn(stop(state.clone(), id));
        }
        let mut blocked = Blocked::default();
        let mut next_ms = None;
        let due = async {
            // First, because it stops what is past its deadline.
            let queued = messages.due().await?;
            anyhow::Ok((queued, provider_wait::look(&state).await?))
        };
        match due.await {
            Ok((
                queued,
                Due {
                    ready,
                    next_ms: next,
                },
            )) => {
                next_ms = queued.next_ms.into_iter().chain(next).min();
                if pause.is_over() {
                    blocked = start_ready(&state, ready, queued, &mut starts);
                }
            }
            Err(error) => {
                tracing::warn!(%error, "could not read the queued messages");
                pause.begin();
            }
        }
        tokio::select! {
            () = messages.news() => {}
            () = state.turn_limiter.freed(), if blocked.slot => {}
            () = state.runtime.session_freed(), if blocked.session => {}
            () = until(next_ms) => {}
            () = pause.end() => {}
            Some(saved) = starts.join_next() => match saved {
                Ok(true) => pause.delay = FIRST_RETRY,
                _ => pause.begin(),
            },
        }
    }
}

/// The longest that the dispatcher sleeps toward a moment of the clock. The timer of
/// the runtime stands still while the computer sleeps, so after this long it reads the
/// table again. The same 30 seconds as `LOOK_EVERY` of `provider_wait.rs`.
pub(super) const LOOK_EVERY: Duration = Duration::from_secs(30);

/// Wait until this moment of the clock, or [`LOOK_EVERY`] if that is sooner. The
/// caller reads the table again and asks again.
async fn until(ms: Option<i64>) {
    let Some(ms) = ms else {
        return pending().await;
    };
    let left = (ms - Utc::now().timestamp_millis()).max(0) as u64;
    sleep(Duration::from_millis(left).min(LOOK_EVERY)).await;
}

impl Blocked {
    /// A turn slot and the session, if both are free and the session is not to go on
    /// first with the turn that a restart cut off, and nobody is taking a turn of it
    /// back. The lease goes with the start, so nothing starts twice. `for_person` can
    /// have a slot that programs leave to people.
    fn seat(
        &mut self,
        state: &AppState,
        session_id: SessionId,
        for_person: bool,
    ) -> Option<(TurnPermit, SessionOperationLease)> {
        if state.session_messages.is_interrupted(session_id) {
            return None;
        }
        // A person's undo goes before the next queued message.
        if state.session_messages.is_undo_pending(session_id) {
            return None;
        }
        // Asked first. A slot that is given back wakes the dispatcher again at once, while
        // something else waits for one.
        if state.runtime.is_in_use(session_id) {
            self.session = true;
            return None;
        }
        let Ok(permit) = state.turn_limiter.try_acquire_for(for_person) else {
            self.slot = true;
            return None;
        };
        let lease = state.runtime.try_session_operation(session_id);
        self.session |= lease.is_err();
        Some((permit, lease.ok()?))
    }
}

/// Start what has a free session and a free slot, each on a task of its own, so
/// that a slow start holds nothing up. A chat that `waited` comes first, with whether a
/// person waits for it, because that person was told the time. A result goes before new
/// work, and nobody sits in front of either, so both leave the slots of people alone.
fn start_ready(
    state: &AppState,
    waited: Vec<((RequestId, SessionId), bool)>,
    queued: DueMessages,
    starts: &mut JoinSet<bool>,
) -> Blocked {
    let mut blocked = Blocked::default();
    for ((id, session_id), for_person) in waited {
        if let Some((permit, lease)) = blocked.seat(state, session_id, for_person) {
            starts.spawn(start(state.clone(), AgentTurnId(id), permit, lease));
        }
    }
    for session_id in queued.wakes {
        if let Some((permit, lease)) = blocked.seat(state, session_id, false) {
            starts.spawn(wakes::wake(state.clone(), permit, lease));
        }
    }
    for (id, session_id) in queued.ready {
        if let Some((permit, lease)) = blocked.seat(state, session_id, false) {
            starts.spawn(start(state.clone(), AgentTurnId(id), permit, lease));
        }
    }
    blocked
}

/// Start the next turn of a message, or end the message if it can never start.
/// False when the table could not be used, and it is to be tried again.
async fn start(
    state: AppState,
    id: AgentTurnId,
    permit: TurnPermit,
    lease: SessionOperationLease,
) -> bool {
    let messages = &state.session_messages;
    let (saved, claim) = match messages.claim_due(id, &state.runtime).await {
        Ok(Some(claimed)) => claimed,
        Ok(None) => return messages.is_saved(id),
        Err(error) => {
            tracing::warn!(message_id = %id, %error, "could not look up a message that is due");
            return false;
        }
    };
    let SavedRequest {
        request, device, ..
    } = saved;
    let has_waited = claim.has_waited();
    let claim = Some(claim);
    match turn_continuation::admit(&state, request, permit, lease, claim, device).await {
        Ok(_) => true,
        Err(refusal) if [NOT_SAVED, LOOKUP_FAILED].contains(&refusal.as_str()) => false,
        Err(refusal) => {
            tracing::warn!(message_id = %id, refusal, "a message cannot start");
            let mut outcome = Outcome::not_admitted(&refusal);
            if has_waited {
                // It can have been settled already, and then it waits for what it has sent.
                outcome = outcome.after_a_turn();
            }
            messages.end(id, outcome).await;
            messages.is_saved(id)
        }
    }
}

/// Tell the turn of a message that it stops, or kill the command that a job is.
async fn stop(state: AppState, id: AgentTurnId) {
    if state.session_messages.jobs.stop(id.0) {
        return;
    }
    if let Some(turn_id) = state.session_messages.turn_to_stop(id).await {
        let _ = tell_turn_to_stop(&state, turn_id, turn_id).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn in_ms(ms: i64) -> Option<i64> {
        Some(Utc::now().timestamp_millis() + ms)
    }

    /// The clock of the runtime stands still while the computer sleeps, so a moment
    /// that is an hour away on the wall clock is looked at again after the cap.
    #[tokio::test(start_paused = true)]
    async fn a_moment_far_away_is_looked_at_again_within_the_cap() {
        let start = Instant::now();
        until(in_ms(3_600_000)).await;
        assert_eq!(start.elapsed(), LOOK_EVERY);
    }

    #[tokio::test(start_paused = true)]
    async fn a_near_moment_is_waited_for_exactly() {
        let start = Instant::now();
        until(in_ms(5_000)).await;
        let waited = start.elapsed();
        assert!(waited <= Duration::from_secs(5), "{waited:?}");
        assert!(waited >= Duration::from_millis(4_000), "{waited:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_moment_that_passed_does_not_wait() {
        let start = Instant::now();
        until(in_ms(-60_000)).await;
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_due_waits_for_ever() {
        let start = Instant::now();
        let waited = tokio::time::timeout(Duration::from_secs(86_400), until(None)).await;
        assert!(waited.is_err());
        assert_eq!(start.elapsed(), Duration::from_secs(86_400));
    }
}
