//! Moves a turn to another provider when the one it asked cannot serve it.

use super::*;

/// An observed refusal is evidence about fallback eligibility, never a probe.
/// Explicit primary attempts can re-prove service before this bound expires.
pub(crate) const PROVIDER_REFUSAL_TTL: std::time::Duration = std::time::Duration::from_secs(300);

#[derive(Debug, Default)]
pub(crate) struct ProviderRefusalQuarantine {
    // Closed provider identifiers bound the map; no credential contents.
    rejected_at: std::sync::Mutex<HashMap<&'static str, Instant>>,
}

impl ProviderRefusalQuarantine {
    pub(crate) fn note_auth_rejected(&self, provider: &ProviderId, now: Instant) {
        self.lock().insert(provider.as_str(), now);
    }

    pub(crate) fn clear(&self, provider: &ProviderId) {
        self.lock().remove(provider.as_str());
    }

    pub(crate) fn is_quarantined(&self, provider: &ProviderId, now: Instant) -> bool {
        self.lock()
            .get(provider.as_str())
            .is_some_and(|at| now.saturating_duration_since(*at) < PROVIDER_REFUSAL_TTL)
    }

    pub(crate) fn fallback_candidates(
        &self,
        env: &ProviderEnv,
        failed: &ProviderConfig,
        now: Instant,
        fallback: Option<&agentdir::ModelFallback>,
    ) -> Vec<ProviderConfig> {
        ocean_providers::turn_fallback_candidates(env, failed, |selection| {
            fallback.is_none_or(|policy| policy.allows(selection))
        })
        .into_iter()
        .filter(|config| !self.is_quarantined(&config.selection.provider, now))
        .collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<&'static str, Instant>> {
        self.rejected_at
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl AgentRuntime {
    /// Selection-time provider failover (OCEAN-275).
    ///
    /// Given the effective per-turn state, returns a state whose provider is
    /// *ready* to serve the turn:
    /// - if the requested provider is already ready, returns it unchanged;
    /// - otherwise resolves the highest-priority ready *alternate* that
    ///   passes native dispatch controls, logs the reroute, and returns its state;
    /// - if no alternate is ready, returns `Err(message)` describing that **all**
    ///   providers are degraded — a clear failure instead of a silent hang or a
    ///   bare single-provider preflight error.
    ///
    /// This is the fully-safe failover point: it runs before any turn work, so
    /// swapping providers here can never replay output or side effects.
    ///
    /// `env` is the process-environment snapshot resolved once per turn; the
    /// fallback candidates are drawn from it so credentials line up with the
    /// primary's. Taking it as a parameter (rather than reading the process env
    /// here) keeps the policy deterministic and unit-testable. Refusal memory
    /// filters alternates only; an explicit ready primary may re-prove service.
    pub(crate) fn resolve_turn_state_with_failover(
        requested: RuntimeState,
        env: &ProviderEnv,
        quarantine: &ProviderRefusalQuarantine,
        now: Instant,
        control: &PromptControl,
        cwd: &str,
    ) -> Result<RuntimeState, String> {
        // Ready primary → use it as-is. This is the overwhelmingly common path
        // and adds only a readiness check (no env re-resolution).
        let Some(primary_detail) = Self::preflight_error_for(&requested) else {
            return Ok(requested);
        };

        // Primary is degraded. Look for a ready alternate, resolved from the same
        // environment the primary used (so credentials line up).
        let primary = requested.provider_config.selection.provider.clone();
        let primary_model = requested.provider_config.selection.model.clone();
        let candidates = quarantine.fallback_candidates(
            env,
            &requested.provider_config,
            now,
            control.fallback_policy(),
        );
        match compatible_fallback(candidates, control, cwd) {
            Some(alt_state) => {
                tracing::warn!(
                    primary_provider = primary.as_str(),
                    primary_model = %primary_model,
                    fallback_provider =
                        alt_state.provider_config.selection.provider.as_str(),
                    fallback_model = %alt_state.provider_config.selection.model,
                    "provider degraded at selection; routing turn to ready fallback provider"
                );
                Ok(alt_state)
            }
            None => {
                if control.exact_model {
                    return Err(primary_detail);
                }
                if let Some(fallback) = &control.agent_fallback {
                    return Err(fallback.unavailable(&primary_model, &primary_detail));
                }
                Err(format!(
                    "all providers degraded: {primary_detail}. No compatible ready fallback provider \
                     is configured (set credentials for an alternate, or configure \
                     {} to point at a ready one).",
                    ocean_providers::ENV_PROVIDER_FALLBACK
                ))
            }
        }
    }

    /// Run one turn against `state`, failing over once to the next ready
    /// alternate on a **pre-stream** availability failure (OCEAN-275).
    ///
    /// Bounded and safe:
    /// - the primary attempt runs first;
    /// - failover is attempted only when [`failover_eligible`] is true — i.e. the
    ///   attempt streamed *no* output (so no model output / tool side effect can
    ///   be replayed) **and** the error is transient/availability. A mid-stream
    ///   failure, a user/content error, or a cancellation is returned as-is;
    /// - at most ONE alternate is tried (the highest-priority ready provider
    ///   compatible with native dispatch controls), so failover can never fan out or
    ///   loop. If the alternate also fails, its error is returned.
    ///
    /// Unwrap the internal [`TurnFailure`] and keep the underlying error type
    /// when adding terminal context, so status mapping still sees `AgentError`.
    ///
    /// `env` is the same per-turn environment snapshot used for selection-time
    /// failover, so the connect-failure fallback draws from the identical
    /// candidate list.
    ///
    /// On `Err`, `failure` holds output and usage from the failed attempt, including what was already
    /// billed for (the rounds it completed and checkpointed); it stays zero
    /// when the attempt failed before any round finished.
    pub(crate) async fn run_turn_with_failover(
        &self,
        mut req: PromptRequest,
        mut control: PromptControl,
        state: RuntimeState,
        env: &ProviderEnv,
        lease: &SessionOperationLease,
        failure: &mut FailedTurnOutput,
    ) -> anyhow::Result<TurnOutcome> {
        // Pin an implicit new session once for the whole primary+fallback
        // attempt. Otherwise each dispatch mints independently, orphaning the
        // primary's durable accepted-user checkpoint on pre-stream failover.
        if req.session_id.is_none() {
            req.session_id = Some(lease.id);
            req.create_if_missing = true;
        }
        failure.session_id = req.session_id;

        let session_id = req
            .session_id
            .expect("run_turn_with_failover pins a session id");
        // One serialization guard owns the entire primary → optional fallback
        // transaction. Releasing it between attempts would let another turn
        // append after the primary's accepted-user checkpoint, so the fallback
        // could reuse the wrong row or fail its invariant check.
        anyhow::ensure!(
            lease.session_id() == session_id,
            "session operation lease does not match prompt session"
        );

        let attempted_provider = state.provider_config.selection.provider.clone();
        let (turn, effective_state) = match self
            .dispatch_turn(req.clone(), control.clone(), &state, false)
            .await
        {
            Ok(turn) => {
                self.provider_quarantine.clear(&attempted_provider);
                (turn, state)
            }
            Err(e) => {
                // Auth refusal is not availability, so record before that gate.
                self.note_auth_rejection(&e, &attempted_provider);
                if !failover_eligible(&e) {
                    // Mid-stream, user-error, or non-availability — final. Unwrap
                    // any TurnFailure wrapper so the caller sees the bare error.
                    let refusal = !control.exact_model
                        && control.agent_fallback.is_some()
                        && e.downcast_ref::<TurnFailure>()
                            .is_some_and(|turn| !turn.streamed_output)
                        && auth_rejection_status(&e).is_some();
                    let error = take_turn_failure(e, failure);
                    return if refusal {
                        let model = &state.provider_config.selection.model;
                        Err(error.context(control.with_requested_model_error(format!(
                            "{model} is not available (provider refused login)"
                        ))))
                    } else {
                        Err(error)
                    };
                }
                // A ready unrelated primary never waits on Claude's issuer.
                if ocean_providers::has_claude_fallback_matching(
                    env,
                    &state.provider_config.selection,
                    |selection| control.permits_fallback(selection),
                ) && !self
                    .provider_quarantine
                    .is_quarantined(&ProviderId::ClaudeCode, self.provider_now())
                {
                    oauth_refresh::ensure_native_claude_fresh(env.clone()).await;
                }
                // Pre-stream availability failure: try ONE ready alternate.
                let candidates = self.provider_quarantine.fallback_candidates(
                    env,
                    &state.provider_config,
                    self.provider_now(),
                    control.fallback_policy(),
                );
                let Some(alt_state) = compatible_fallback(candidates, &control, &req.cwd) else {
                    let reason = reroute_reason_for(&e);
                    let error = take_turn_failure(e, failure);
                    return if control.exact_model {
                        Err(error)
                    } else if let Some(fallback) = &control.agent_fallback {
                        let model = &state.provider_config.selection.model;
                        Err(error.context(
                            control.with_requested_model_error(fallback.unavailable(model, reason)),
                        ))
                    } else if attempted_provider == ProviderId::Mesh {
                        Err(error.context("The mesh model is not answering."))
                    } else {
                        Err(error)
                    };
                };
                tracing::warn!(
                    primary_provider = attempted_provider.as_str(),
                    fallback_provider =
                        alt_state.provider_config.selection.provider.as_str(),
                    fallback_model = %alt_state.provider_config.selection.model,
                    reason = reroute_reason_for(&e),
                    error = %e,
                    "provider call failed before streaming; failing over to ready alternate"
                );
                // OCEAN-275 honesty: announce the reroute on the event stream —
                // this is the path a 429'd/suspended provider takes, and it used
                // to swap models with zero operator-visible signal. The reason
                // is a FIXED class (rate limited / server error / connection
                // failed), never the raw provider error body, which can carry
                // upstream response content and credentials into durable storage.
                // Also record it on the session so a later session read shows
                // the requested model did not run.
                let reason = reroute_reason_for(&e).to_string();
                // Preserve the operator's ORIGINAL request across a second-stage
                // (pre-stream) reroute: if selection-time failover already
                // recorded A→B and B now fails pre-stream, keep A — never
                // overwrite it with B and lose what the operator asked for.
                if control.requested_model.is_none() {
                    control.requested_model = Some(state.provider_config.selection.model.clone());
                    control.requested_provider = Some(
                        state
                            .provider_config
                            .selection
                            .provider
                            .as_str()
                            .to_string(),
                    );
                }
                control.reroute_reason = Some(reason.clone());
                if let Some(sink) = control.event_sink.as_ref() {
                    // Same route-pair notion as the selection-time site: the
                    // alternate always differs in provider, but the MODEL ids
                    // can be identical — qualify both strings then, so the
                    // event never reads as a no-op.
                    let alt_selection = &alt_state.provider_config.selection;
                    let requested_model_str = control
                        .requested_model
                        .clone()
                        .unwrap_or_else(|| state.provider_config.selection.model.clone());
                    let requested_provider_str =
                        control.requested_provider.clone().unwrap_or_else(|| {
                            state
                                .provider_config
                                .selection
                                .provider
                                .as_str()
                                .to_string()
                        });
                    let _ = sink.send(AgentEvent::ModelRerouted {
                        session_id: req.session_id.map(|s| s.to_string()),
                        requested: reroute_event_route(
                            &requested_model_str,
                            &requested_provider_str,
                            &alt_selection.model,
                        ),
                        effective: reroute_event_route(
                            &alt_selection.model,
                            alt_selection.provider.as_str(),
                            &requested_model_str,
                        ),
                        reason,
                    });
                }
                // Single bounded retry on the alternate. Whatever it returns is
                // final (success or failure) — no further fan-out.
                // The primary already persisted the accepted user row. Reuse
                // it rather than appending the same prompt a second time.
                let alt_provider = alt_state.provider_config.selection.provider.clone();
                // The primary never streamed, so it made no tool call whose
                // activity a review would need; only the attempt that ran
                // contributes to the advisor's view.
                let turn = match self
                    .dispatch_turn(req.clone(), control.clone(), &alt_state, true)
                    .await
                {
                    Ok(turn) => {
                        self.provider_quarantine.clear(&alt_provider);
                        turn
                    }
                    Err(error) => {
                        self.note_auth_rejection(&error, &alt_provider);
                        return Err(take_turn_failure(error, failure));
                    }
                };
                (turn, alt_state)
            }
        };

        // Stop hooks (the ocean-hooks seam): the turn completed and persisted;
        // before releasing it, give configured `[[hooks.Stop]]` subprocesses a
        // chance to block the stop and continue the session with new input —
        // the generic "reply before you sleep" engagement gate external
        // channels (stitchpad pads, review queues, notifiers) plug into
        // without Ocean core knowing them. Still under the session lock, so
        // continuation turns are part of this turn's transaction. No hooks
        // configured → zero cost, identical behavior.
        Ok(self
            .run_stop_hook_continuations(turn, &req, &control, &effective_state)
            .await)
    }

    fn note_auth_rejection(&self, error: &anyhow::Error, provider: &ProviderId) {
        let Some(status) = auth_rejection_status(error) else {
            return;
        };
        tracing::warn!(
            provider = provider.as_str(),
            status,
            ttl_secs = PROVIDER_REFUSAL_TTL.as_secs(),
            "provider refused credentials; temporarily suppressing fallback target"
        );
        self.provider_quarantine
            .note_auth_rejected(provider, self.provider_now());
    }
}

/// Classify whether a failed turn is eligible for provider failover (OCEAN-275).
///
/// Two conditions, both required:
/// 1. **Nothing streamed.** A turn that already emitted content or a tool event
///    must not be retried on another provider (it would replay side effects).
///    A bare `anyhow::Error` that isn't a [`TurnFailure`] is treated as
///    "streamed/unknown" → not eligible, the conservative default.
/// 2. **Availability error.** The underlying failure must be transient/
///    availability (connect/timeout, 429, 5xx, a spent quota or balance, a
///    model outside the plan, missing credential, or an exhausted-retry
///    wrapping one of those) — not a user/content error that would fail
///    identically on any provider.
///
/// Returns `None` when not eligible, otherwise `Some(())` (the caller already
/// holds the context it needs to pick the alternate).
pub(crate) fn failover_eligible(err: &anyhow::Error) -> bool {
    // Must be a TurnFailure that did not stream — otherwise mid-stream/unknown.
    let Some(turn) = err.downcast_ref::<TurnFailure>() else {
        return false;
    };
    if turn.streamed_output {
        return false;
    }
    // The wrapped error must be an availability/transient one. The chain is
    // anyhow(TurnFailure) → anyhow(inner) → AgentError → ocean_protocol::Error.
    // Recover the protocol error: AgentError::Provider holds it; otherwise the
    // failure isn't a provider-availability problem (e.g. a join error).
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
            FailureClass::LoginRejected | FailureClass::Declined | FailureClass::BadRequest => {
                "provider error"
            }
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

/// Only an observed 401/403 refuses service; retry wrappers preserve the cause.
/// Availability, request and cancellation errors carry no credential evidence.
pub(crate) fn auth_rejection_status(error: &anyhow::Error) -> Option<u16> {
    fn status(error: &ocean_protocol::Error) -> Option<u16> {
        match error {
            ocean_protocol::Error::ProviderError { status, .. }
                if *status == 401 || *status == 403 =>
            {
                Some(*status)
            }
            ocean_protocol::Error::RetryExhausted { source, .. } => status(source),
            _ => None,
        }
    }
    let inner = error
        .downcast_ref::<TurnFailure>()
        .map_or(error, |turn| &turn.error);
    match inner.downcast_ref::<AgentError>() {
        Some(AgentError::Provider(error)) => status(error),
        _ => None,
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

// A rejected native route cannot serve as an automatic fallback. Keep the
// explicit route and dispatch checks in place for all actual attempts.
pub(crate) fn compatible_fallback(
    candidates: Vec<ProviderConfig>,
    control: &PromptControl,
    cwd: &str,
) -> Option<RuntimeState> {
    candidates
        .into_iter()
        .map(state_from_provider_config)
        .find(|state| validate_native_cli_control(&state.model, control, cwd).is_ok())
}
