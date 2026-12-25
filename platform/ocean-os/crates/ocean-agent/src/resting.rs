//! A turn that no route can serve now leaves word when one is back, so that its
//! caller can wait and let it go on. The rounds that it finished are saved: the
//! turn that goes on asks only the round that nobody answered.

use std::sync::{Arc, Mutex, PoisonError};

use anyhow::Context as _;
use ocean_core::RequestId;
use ocean_providers::{ProviderConfig, ProviderEnv, RestingRoute};

use super::{failover, session, AgentRuntime, PromptControl, SessionOperationLease, TurnEnding};

/// The routes that could not serve a turn and will be able to by themselves.
#[derive(Clone, Debug, Default)]
pub struct Resting {
    /// Those at a limit that ends, the first one back first.
    pub limits: Vec<RestingRoute>,
    /// The model that the turn asked for, if it is only down or out of reach. It may be
    /// back long before the limit of another route ends.
    pub own: Option<RestingRoute>,
}

impl Resting {
    /// What a chat waits for.
    pub fn into_waits(self) -> Vec<RestingRoute> {
        self.own.map_or(self.limits, |own| vec![own])
    }
}

/// Where a turn leaves the routes that rest. Empty unless that is why it failed.
#[derive(Clone, Debug, Default)]
pub struct RestingRoutes(Arc<Mutex<Resting>>);

impl RestingRoutes {
    pub fn get(&self) -> Resting {
        let resting = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        resting.clone()
    }

    pub(crate) fn set(&self, resting: Resting) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = resting;
    }
}

/// The rounds that are left of a turn's limit after this many. `None` for none.
pub fn rounds_left(max_turns: Option<u32>, done: u32) -> Option<u32> {
    let left = super::effective_max_turns(max_turns).saturating_sub(done);
    (left > 0).then_some(left)
}

impl PromptControl {
    /// Go on with the request that ends at this row, as the turn before this one
    /// left it: ask the next round, and add no message.
    pub fn going_on_after(mut self, request: Option<usize>) -> Self {
        self.goes_on_after = request;
        self
    }
}

impl AgentRuntime {
    /// Whether the limit of `route` still holds, as far as Ocean knows.
    pub fn route_rests(&self, route: &RestingRoute) -> bool {
        ocean_providers::route_rests(&self.turn_env(), route)
    }

    /// The turn that has just ended goes on later. The `TurnEnd` hooks hear of the
    /// one that finishes the work.
    pub fn goes_on_later(&self, lease: &SessionOperationLease) {
        let mut ended = lease.ended.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(ended) = ended.as_mut() {
            ended.withdraw();
        }
    }

    /// The chat waited after `turn` and does not go on by itself after all. Its hooks
    /// hear how that turn ended, unless another one has run since, which had an end of
    /// its own.
    pub fn stopped_waiting(
        &self,
        lease: &SessionOperationLease,
        turn: RequestId,
        outcome: TurnEnding,
    ) {
        let session = match session::load_resumable(&self.config_dir, lease.id) {
            Ok(session) => session,
            Err(error) => {
                tracing::warn!(session_id = %lease.id, %error, "the hooks could not hear that a chat no longer waits");
                return;
            }
        };
        let is_last = |it: &session::Session| {
            let last = it.durable_turn.as_ref();
            last.is_some_and(|last| last.request_id == turn)
        };
        let session = session.filter(is_last);
        *lease.ended.lock().unwrap_or_else(PoisonError::into_inner) =
            session.and_then(|session| self.turn_hooks.ended_with(&session, outcome));
    }

    /// A turn cannot begin, because `asked` is not ready. One that has waited waits
    /// again if that passes by itself.
    pub(crate) async fn wait_until_ready(
        &self,
        env: &ProviderEnv,
        asked: &ProviderConfig,
        control: &PromptControl,
        lease: &SessionOperationLease,
    ) {
        let Some(request) = control.goes_on_after else {
            return;
        };
        if !failover::is_out_of_reach(env, asked).await {
            return;
        }
        // The turn after this one goes on where this one would have.
        match self.take_over_request(lease, request) {
            Ok(_) => {
                control.resting.set(Resting {
                    limits: Vec::new(),
                    own: Some(RestingRoute::out_of_reach(&asked.selection)),
                });
            }
            Err(error) => tracing::warn!(%error, "a turn cannot wait for its provider again"),
        }
    }

    /// Make the `request` of an earlier turn that of the admitted one, and tell how
    /// many rows are there already. Their tokens were counted.
    pub(crate) fn take_over_request(
        &self,
        lease: &SessionOperationLease,
        request: usize,
    ) -> anyhow::Result<usize> {
        let session = session::load_resumable(&self.config_dir, lease.session_id())?;
        let mut session = session.context("session not found")?;
        let rows = session.messages.len();
        anyhow::ensure!(request <= rows, "the request to go on with is gone");
        let turn = session.durable_turn.as_mut();
        turn.context("no admitted turn")?.accepted_user_boundary = Some(request);
        session::save(&self.config_dir, &session)?;
        Ok(rows)
    }
}
