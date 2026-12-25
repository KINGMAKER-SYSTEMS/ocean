//! Moves a turn to another provider when the one it asked cannot serve it.
//!
//! A turn that has not started yet moves when its provider is not ready. A turn
//! that runs moves when a model round failed and had shown nothing: the rounds
//! before it are saved, so the next route gets the same history and answers only
//! that round. [`ocean_providers::turn_fallback_candidates`] says which routes
//! there are, best first. Each one is asked at most once.

use super::*;

impl AgentRuntime {
    /// The state that serves the turn: `requested` when it is ready, otherwise the
    /// first route that can stand in for it. No turn work has run yet, so this is
    /// always safe. `Err` says why there is none.
    ///
    /// `env` is the process-environment snapshot resolved once per turn, so
    /// credentials line up with the primary's. Remembered refusals filter
    /// alternates only; an explicit ready primary may re-prove service.
    pub(crate) fn resolve_turn_state_with_failover(
        requested: RuntimeState,
        env: &ProviderEnv,
        control: &PromptControl,
        chat_route: Option<&str>,
    ) -> Result<RuntimeState, String> {
        // The overwhelmingly common path: only a readiness check.
        let readiness = requested.provider_config.readiness();
        if readiness.ok {
            return Ok(requested);
        }
        Self::stand_in_for(requested, &readiness, env, control, chat_route)
    }

    /// [`Self::resolve_turn_state_with_failover`] for a route that is not ready.
    pub(crate) fn stand_in_for(
        requested: RuntimeState,
        readiness: &ProviderReadiness,
        env: &ProviderEnv,
        control: &PromptControl,
        chat_route: Option<&str>,
    ) -> Result<RuntimeState, String> {
        let primary_detail = Self::unready_detail(readiness);
        let primary = &requested.provider_config.selection;
        let tried = std::slice::from_ref(&requested.provider_config);
        if let Some(next) = next_route(env, tried, control, chat_route) {
            let fallback = &next.provider_config.selection;
            tracing::warn!(
                primary_provider = primary.provider.as_str(),
                primary_model = %primary.model,
                fallback_provider = fallback.provider.as_str(),
                fallback_model = %fallback.model,
                "provider degraded at selection; routing turn to ready fallback provider"
            );
            return Ok(next);
        }
        if let Some(ocean_providers::ProviderConfigError::NativeCliNoAnswer { .. }) =
            &readiness.error
        {
            // Perhaps this machine is only busy, and nothing else can answer.
            tracing::warn!(detail = %primary_detail, "no other route is ready; trying it all the same");
            return Ok(requested);
        }
        if control.exact_model {
            return Err(primary_detail);
        }
        if let Some(policy) = &control.agent_fallback {
            return Err(policy.unavailable(&primary.model, &primary_detail));
        }
        Err(format!(
            "all providers degraded: {primary_detail}. No other route is ready that has answered \
             a turn before. Choose another model, or list one in {}.",
            ocean_providers::ENV_PROVIDER_FALLBACK
        ))
    }

    /// `provider/model` on which this chat last finished a turn.
    pub(crate) fn chat_route(&self, id: SessionId) -> Option<String> {
        let session = session::load_resumable(&self.config_dir, id).ok()?;
        session?.finished_route
    }

    /// Run one turn, starting on `state`. While [`failover_eligible`] says so, the
    /// round that failed goes to the next route.
    ///
    /// `tried` holds the route that the turn asked for when `state` already stands
    /// in for it. The first refusal is the one reported when every route refuses.
    ///
    /// The internal [`TurnFailure`] is unwrapped and the underlying error type
    /// kept, so status mapping still sees `AgentError`. On `Err`, `failure` holds
    /// the output and usage of the whole turn, including the rounds already billed
    /// for (completed and checkpointed).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn run_turn_with_failover(
        &self,
        mut req: PromptRequest,
        mut control: PromptControl,
        mut state: RuntimeState,
        mut tried: Vec<ProviderConfig>,
        env: &ProviderEnv,
        lease: &SessionOperationLease,
        failure: &mut FailedTurnOutput,
    ) -> anyhow::Result<TurnOutcome> {
        // Pin an implicit new session once for all attempts. Otherwise each
        // dispatch mints its own and orphans the accepted request of the first.
        if req.session_id.is_none() {
            req.session_id = Some(lease.id);
            req.create_if_missing = true;
        }
        failure.session_id = req.session_id;
        // One serialization guard owns all attempts. Released between them, it
        // would let another turn append after this one's accepted request.
        anyhow::ensure!(
            req.session_id == Some(lease.session_id()),
            "session operation lease does not match prompt session"
        );

        // The route that was not ready did not get this far.
        let mut refusals: Vec<(String, String)> = control
            .requested_model
            .clone()
            .zip(control.reroute_reason.clone())
            .into_iter()
            .collect();
        let mut first_error = None;
        // The finished rounds when a round was fitted to a smaller window. A second
        // refusal of the same round is final.
        let mut refitted = None;
        let stood_in = !tried.is_empty();
        let turn = loop {
            let goes_on =
                first_error.is_some() || refitted.is_some() || failure.earlier_rows.is_some();
            let carried = goes_on.then_some(&*failure);
            let error = match self
                .dispatch_turn(req.clone(), control.clone(), &state, carried)
                .await
            {
                Ok(turn) => break turn,
                Err(error) => error,
            };
            let moves_on = failover_eligible(&error);
            let reason = reroute_reason_for(&error);
            let needs_refit = local_window::needs_refit(&error, &state);
            let error = take_turn_failure(error, failure);
            if needs_refit && refitted != Some(failure.model_rounds) {
                refitted = Some(failure.model_rounds);
                continue;
            }
            let from = state.provider_config.selection.clone();
            if !moves_on {
                return Err(stand_in_failed(&refusals, first_error, &from.model, error));
            }

            tried.push(state.provider_config);
            refusals.push((from.model.clone(), reason.to_string()));
            let chat_route = self.chat_route(lease.id);
            renew_stand_ins(env, &tried, &control, chat_route.as_deref()).await;
            let Some(next) = next_route(env, &tried, &control, chat_route.as_deref()) else {
                let asked = &tried[0];
                let limits = resting_routes(env, &tried, &control, chat_route.as_deref());
                let error = first_error.unwrap_or(error);
                let error = all_refused(&control, &asked.selection, &refusals, error);
                let error = with_free_again(error, limits.first());
                let can_wait = control.goes_on_after.is_some() || !limits.is_empty();
                // The first refusal is that of a stand-in if the turn began with one.
                let own_is_down = can_wait
                    && match stood_in {
                        true => is_out_of_reach(env, asked).await,
                        false => is_outage(&error),
                    };
                let own = own_is_down.then(|| RestingRoute::out_of_reach(&asked.selection));
                control.resting.set(Resting { limits, own });
                return Err(error);
            };
            let to = &next.provider_config.selection;
            tracing::warn!(
                primary_provider = from.provider.as_str(),
                fallback_provider = to.provider.as_str(),
                fallback_model = %to.model,
                finished_rounds = failure.model_rounds,
                reason,
                "provider call failed before it showed anything; the next route answers this round"
            );
            // Announced on the event stream and recorded on the session: a swapped
            // model must never be silent.
            control.note_reroute(req.session_id, &from, to, reason);
            first_error.get_or_insert(error);
            state = next;
        };

        // A continuation is no further move, and the chat has the line of this one.
        control.reroute_notice = None;

        // The turn is complete and saved, and its session still belongs to it, so what
        // a `Stop` hook adds is a part of the same turn.
        Ok(self
            .run_stop_hook_continuations(turn, &req, &control, &state)
            .await)
    }
}

impl PromptControl {
    /// Record that the turn moves on, and tell the clients. What the operator
    /// asked for stays the requested route, also after a second move.
    ///
    /// A route is a pair of provider and model: the same model through another
    /// provider is a move too. `reason` is a FIXED class, never the raw provider
    /// error body, which can carry upstream response content and credentials into
    /// durable storage.
    pub(crate) fn note_reroute(
        &mut self,
        session_id: Option<SessionId>,
        from: &ocean_providers::ModelSelection,
        to: &ocean_providers::ModelSelection,
        reason: &str,
    ) {
        let (model, provider) = match (&self.requested_model, &self.requested_provider) {
            (Some(model), Some(provider)) => (model.clone(), provider.clone()),
            _ => (from.model.clone(), from.provider.as_str().to_string()),
        };
        let requested = reroute_event_route(&model, &provider, &to.model);
        let effective = reroute_event_route(&to.model, to.provider.as_str(), &model);
        let notice = ocean_agent_sdk::notices::model_rerouted(&requested, &effective, reason);
        self.reroute_notice = Some(notice);
        if let Some(sink) = &self.event_sink {
            let _ = sink.send(AgentEvent::ModelRerouted {
                session_id: session_id.map(|id| id.to_string()),
                requested,
                effective,
                reason: reason.to_string(),
            });
        }
        self.requested_model = Some(model);
        self.requested_provider = Some(provider);
        self.reroute_reason = Some(reason.to_string());
    }
}

/// Renew the logins of the routes that may go on with the turn. Only a turn that
/// needs one of them waits for its issuer.
pub(crate) async fn renew_stand_ins(
    env: &ProviderEnv,
    tried: &[ProviderConfig],
    control: &PromptControl,
    chat_route: Option<&str>,
) {
    let permits = |it: &ocean_providers::ModelSelection| control.permits_fallback(it);
    let providers = ocean_providers::stand_in_providers(env, tried, chat_route, permits);
    let renewals = providers
        .iter()
        .map(|provider| oauth_refresh::ensure_login_fresh(env, provider));
    futures::future::join_all(renewals).await;
}

/// The best route that is not in `tried` and that this turn allows.
fn next_route(
    env: &ProviderEnv,
    tried: &[ProviderConfig],
    control: &PromptControl,
    chat_route: Option<&str>,
) -> Option<RuntimeState> {
    let named = names_stand_ins(control);
    ocean_providers::turn_fallback_candidates(env, tried, chat_route, named, |it| {
        control.permits_fallback(it)
    })
    .into_iter()
    .next()
    .map(state_from_provider_config)
}

/// Whether the turn's agent lists its stand-ins one by one.
fn names_stand_ins(control: &PromptControl) -> bool {
    let policy = control.fallback_policy();
    matches!(policy, Some(agentdir::ModelFallback::Allow(_)))
}

/// The routes that could go on with this turn once their limit is over.
fn resting_routes(
    env: &ProviderEnv,
    tried: &[ProviderConfig],
    control: &PromptControl,
    chat_route: Option<&str>,
) -> Vec<RestingRoute> {
    let named = names_stand_ins(control);
    ocean_providers::resting_routes(env, tried, chat_route, named, |it| {
        control.permits_fallback(it)
    })
}

/// Whether the provider is down or cannot be reached. That passes, but nobody knows when.
fn is_outage(error: &anyhow::Error) -> bool {
    use ocean_protocol::FailureClass::{Overloaded, Unreachable};
    matches!(
        error.downcast_ref(),
        Some(AgentError::Provider(error))
            if matches!(error.root().failure().class, Overloaded | Unreachable)
    )
}

/// Whether `route` is not ready for a reason that passes by itself: its login hub does
/// not answer, or its login could not be renewed just now.
pub(crate) async fn is_out_of_reach(env: &ProviderEnv, route: &ProviderConfig) -> bool {
    use ocean_providers::ProviderConfigError::{LoginHubUnavailable, MissingCredential};
    match route.readiness().error {
        Some(LoginHubUnavailable { missing_key, .. }) => !missing_key,
        Some(MissingCredential { .. }) => {
            let provider = &route.selection.provider;
            // It can have been renewed while a stand-in was at work.
            let is_there = || ocean_providers::resolve_credential_for_env(env, provider);
            oauth_refresh::renewal_is_put_off(env, provider).await
                || matches!(is_there(), Ok(Some(_)))
        }
        Some(_) => false,
        // It was not, a moment ago.
        None => true,
    }
}

/// `error` with the time when `first` can answer again.
fn with_free_again(error: anyhow::Error, first: Option<&RestingRoute>) -> anyhow::Error {
    let again = first.and_then(|route| {
        let at = chrono::DateTime::from_timestamp(route.until, 0)?;
        let at = at.with_timezone(&chrono::Local);
        let at = at.format("%Y-%m-%d %H:%M %:z");
        Some(format!("{} can answer again at {at}.", route.model))
    });
    match again {
        Some(again) => {
            let told = format!("{error}\n{again}");
            error.context(told)
        }
        None => error,
    }
}

/// `error`, the first refusal, with the others named beside it.
fn all_refused(
    control: &PromptControl,
    asked: &ocean_providers::ModelSelection,
    refusals: &[(String, String)],
    error: anyhow::Error,
) -> anyhow::Error {
    if control.exact_model {
        return error;
    }
    let ((model, reason), others) = refusals.split_first().expect("a route has refused");
    let mut told = match &control.agent_fallback {
        Some(policy) => policy.unavailable(model, reason),
        None if asked.provider == ProviderId::Mesh => "The mesh model is not answering.".into(),
        None if others.is_empty() => return error,
        None => format!("{model} could not run ({reason}). {error}"),
    };
    if !others.is_empty() {
        let others: Vec<_> = others
            .iter()
            .map(|(model, reason)| format!("{model} ({reason})"))
            .collect();
        told = format!("{told}\nAlso refused: {}", others.join(", "));
    }
    error.context(told)
}

/// `error`, which ended the turn on `stand_in`, with the reason why the model that was
/// asked for did not run. Just `error` when that model itself failed or somebody
/// stopped the turn.
fn stand_in_failed(
    refusals: &[(String, String)],
    first: Option<anyhow::Error>,
    stand_in: &str,
    error: anyhow::Error,
) -> anyhow::Error {
    let stopped = matches!(error.downcast_ref(), Some(AgentError::Cancelled));
    let Some((asked, reason)) = refusals.first().filter(|_| !stopped) else {
        return error;
    };
    let said = first.map(|first| format!(" {first}")).unwrap_or_default();
    let told =
        format!("{asked} could not run ({reason}).{said}\n{stand_in} went on and failed: {error}");
    error.context(told)
}

/// Whether a failed turn can go on with another provider. Both must hold:
///
/// 1. The round that failed showed nothing. One that emitted content or ran a
///    native step must not be asked again (it would replay side effects). A bare
///    `anyhow::Error` that isn't a [`TurnFailure`] is treated as unknown.
/// 2. The provider could not serve it: a limit, an outage, a timeout, a spent
///    account, a rejected login or a model outside the plan, not a request that
///    would fail identically on any provider.
pub(crate) fn failover_eligible(err: &anyhow::Error) -> bool {
    let Some(turn) = err.downcast_ref::<TurnFailure>() else {
        return false;
    };
    if turn.streamed_output {
        return false;
    }
    match turn.error.downcast_ref::<AgentError>() {
        Some(AgentError::Provider(perr)) => perr.is_retryable_availability(),
        Some(
            AgentError::Timeout { .. }
            | AgentError::NativeTimeout { .. }
            | AgentError::IdleTimeout { .. },
        ) => true,
        _ => false,
    }
}

/// A fixed, typed reason string for a provider reroute — never the underlying
/// error's display, which can carry the upstream response body (and any
/// sensitive data near its start) into durable session storage.
pub(crate) fn reroute_reason_for(err: &anyhow::Error) -> &'static str {
    fn classify(e: &ocean_protocol::Error) -> &'static str {
        use ocean_protocol::{Error, FailureClass};
        let e = e.root();
        if e.is_local_unavailable() {
            return "local model busy";
        }
        match e.failure().class {
            FailureClass::RateLimited => "rate limited",
            FailureClass::QuotaSpent => "usage limit reached",
            FailureClass::NoBalance => "no balance",
            FailureClass::ModelUnavailable => "model unavailable",
            FailureClass::Overloaded => "server error",
            FailureClass::Interrupted | FailureClass::Unreachable => "connection failed",
            FailureClass::Cancelled => "cancelled",
            FailureClass::LoginRejected => "login rejected",
            FailureClass::Declined | FailureClass::BadRequest => "provider error",
            FailureClass::Other => match e {
                Error::ProviderError { .. } => "provider error",
                Error::MissingApiKey(_) => "missing credential",
                Error::Io(_) => "connection failed",
                Error::InvalidResponse(_) | Error::Json(_) => "invalid response",
                _ => "provider unavailable",
            },
        }
    }
    let Some(turn) = err.downcast_ref::<TurnFailure>() else {
        return "provider unavailable";
    };
    match turn.error.downcast_ref::<AgentError>() {
        Some(AgentError::Provider(pe)) => classify(pe),
        Some(
            AgentError::Timeout { .. }
            | AgentError::NativeTimeout { .. }
            | AgentError::IdleTimeout { .. },
        ) => "timed out",
        _ => "provider unavailable",
    }
}

/// Render one side of a `ModelRerouted` event. A reroute is a ROUTE change
/// (provider, model) — but when both routes carry the SAME model id, the bare
/// model strings would be identical and the event would read as a no-op
/// ("claude-opus-5-5 → claude-opus-5-5"). In that case each side is qualified
/// with its own route provider (`claude-code/claude-opus-5-5` →
/// `anthropic/claude-opus-5-5`). Different-model reroutes keep the bare model
/// ids, so existing event consumers see exactly what they saw before. Only
/// fixed route identifiers are ever placed in these strings — never provider
/// error text.
pub(crate) fn reroute_event_route(model: &str, provider: &str, other_model: &str) -> String {
    if model == other_model {
        format!("{provider}/{model}")
    } else {
        model.to_string()
    }
}
