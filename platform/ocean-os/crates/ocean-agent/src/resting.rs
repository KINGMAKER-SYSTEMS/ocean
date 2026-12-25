//! A turn that no route can serve now leaves word when one is back, so that its
//! caller can wait and let it go on. The rounds that it finished are saved: the
//! turn that goes on asks only the round that nobody answered.

use std::sync::{Arc, Mutex, PoisonError};

use anyhow::Context as _;
use ocean_providers::{ProviderConfig, ProviderEnv, RestingRoute};

use super::{failover, session, AgentRuntime, PromptControl, SessionOperationLease};

/// Where a turn leaves the routes that rest until their limit is over, the first
/// one back first. Empty unless that is why the turn failed.
#[derive(Clone, Debug, Default)]
pub struct RestingRoutes(Arc<Mutex<Vec<RestingRoute>>>);

impl RestingRoutes {
    pub fn get(&self) -> Vec<RestingRoute> {
        let routes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        routes.clone()
    }

    pub(crate) fn set(&self, resting: Vec<RestingRoute>) {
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
                let route = RestingRoute::out_of_reach(&asked.selection);
                control.resting.set(vec![route]);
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
