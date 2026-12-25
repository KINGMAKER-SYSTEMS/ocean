//! The one task that acts on saved messages (`session_messages.rs`).
//!
//! It wakes each idle chat that is owed results (`wakes.rs`). It starts the oldest
//! queued message of each session that has nothing else to do. Both go the way of any
//! other turn ([`agent_turn_admission`]). It tells the turns
//! of messages that were stopped, and it ends messages that are past their
//! deadline.
//!
//! It never looks around on a timer. It sleeps until a message was queued, was
//! stopped or has ended, until the time of the nearest deadline, start or wake, and,
//! while one of them waits for it, until a session or a turn slot is free.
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
use tokio::{
    task::JoinSet,
    time::{sleep, sleep_until, Instant},
};

use super::{
    session_messages::{Outcome, SavedRequest, FIRST_RETRY, LAST_RETRY, LOOKUP_FAILED, NOT_SAVED},
    tell_turn_to_stop, turn_continuation,
    turn_limiter::TurnPermit,
    wakes, AppState,
};

/// The turn slots that queued messages and wakes leave to people.
pub(crate) const DISPATCH_RESERVED_SLOTS: usize = 4;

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
        match messages.due().await {
            Ok(due) => {
                next_ms = due.next_ms;
                if pause.is_over() {
                    blocked = start_ready(&state, due.wakes, due.ready, &mut starts);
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

/// Wait until this moment of the clock.
async fn until(ms: Option<i64>) {
    let Some(ms) = ms else {
        return pending().await;
    };
    let left = ms - Utc::now().timestamp_millis();
    sleep(Duration::from_millis(left.try_into().unwrap_or(0))).await;
}

impl Blocked {
    /// A turn slot and the session, if both are free and the session is not to go on
    /// with another turn first. The lease goes with the start, so nothing starts twice.
    fn seat(
        &mut self,
        state: &AppState,
        session_id: SessionId,
    ) -> Option<(TurnPermit, SessionOperationLease)> {
        if self.slot || state.session_messages.is_interrupted(session_id) {
            return None;
        }
        let permit = state
            .turn_limiter
            .try_acquire_leaving(DISPATCH_RESERVED_SLOTS);
        let Some(permit) = permit else {
            self.slot = true;
            return None;
        };
        match state.runtime.try_session_operation(session_id) {
            Ok(lease) => Some((permit, lease)),
            Err(_) => {
                self.session = true;
                None
            }
        }
    }
}

/// Start what has a free session and a free slot, each on a task of its own, so
/// that a slow start holds nothing up. A result goes before new work.
fn start_ready(
    state: &AppState,
    owed: Vec<SessionId>,
    ready: Vec<(RequestId, SessionId)>,
    starts: &mut JoinSet<bool>,
) -> Blocked {
    let mut blocked = Blocked::default();
    for session_id in owed {
        if let Some((permit, lease)) = blocked.seat(state, session_id) {
            starts.spawn(wakes::wake(state.clone(), permit, lease));
        }
    }
    for (id, session_id) in ready {
        if let Some((permit, lease)) = blocked.seat(state, session_id) {
            starts.spawn(start(state.clone(), AgentTurnId(id), permit, lease));
        }
    }
    blocked
}

/// Start the turn of a queued message, or end the message if it can never start.
/// False when the table could not be used, and it is to be tried again.
async fn start(
    state: AppState,
    id: AgentTurnId,
    permit: TurnPermit,
    lease: SessionOperationLease,
) -> bool {
    let messages = &state.session_messages;
    let (saved, claim) = match messages.claim_queued(id, &state.runtime).await {
        Ok(Some(claimed)) => claimed,
        Ok(None) => return messages.is_saved(id),
        Err(error) => {
            tracing::warn!(message_id = %id, %error, "could not look up a queued message");
            return false;
        }
    };
    let SavedRequest {
        request, device, ..
    } = saved;
    let claim = Some(claim);
    match turn_continuation::admit(&state, request, permit, lease, claim, device).await {
        Ok(_) => true,
        Err(refusal) if [NOT_SAVED, LOOKUP_FAILED].contains(&refusal.as_str()) => false,
        Err(refusal) => {
            tracing::warn!(message_id = %id, refusal, "a queued message cannot start");
            messages.end(id, Outcome::not_admitted(&refusal)).await;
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
