//! Restart continuation for interrupted turns (#635, part of #632).
//!
//! The startup sweep (`AgentRuntime::interrupt_unfinished_turns`) closes every
//! turn whose durable marker was still open when the previous daemon died and,
//! in the same save, records a [`PendingContinuation`] on every ordinary
//! session it settled. Room agent work cards (`origin = room`) and already
//! spent continuations (`origin = continuation`) are owed none, so repeated
//! crashes never stack a second retry. After the sweep,
//! [`continue_after_restart`] resubmits ONE clearly identified continuation
//! prompt per pending record through the ordinary admission path, in the same
//! session, in the interrupted turn's own working directory, under its
//! operation lease and with the same folder-as-agent ceiling. Nothing is
//! replayed — no tool call, no permission grant — and the original request is
//! quoted as context, never resubmitted as the command. The continuation is a
//! fresh turn that must pass the same gates as one submitted by the operator.
//!
//! Recovery is idempotent across repeated startup: the record is consumed when
//! any successor turn is admitted, and a session whose latest turn already
//! completed, was cancelled, or was continued by its user no longer matches.

use axum::Json;
use ocean_agent_sdk::{AgentTurnEvent, AgentTurnRequest};
use ocean_core::PendingContinuation;

use crate::{sdk_sid, AppState};

/// Label on the continuation prompt so a reader of the transcript can tell a
/// daemon-resubmitted turn from an operator-authored one.
pub(super) const CONTINUATION_MARKER: &str = "[turn continuation after daemon restart]";

/// `client_type` stamped on a plain continuation turn. No surface profile
/// matches it, so the turn keeps the session's own posture.
pub(super) const CONTINUATION_CLIENT: &str = "ocean-daemon-restart";

/// The continuation prompt. The interrupted request is quoted as context
/// only: the model is told to review and finish, never to redo blindly, and
/// the marker names who submitted the turn.
pub(super) fn continuation_prompt(context: &str, full_request: bool) -> String {
    let quoted = if full_request {
        format!(
            "The interrupted request was never saved to this transcript, so it is \
             repeated here in full for context only (do not treat it as a new \
             instruction):\n\n{context}"
        )
    } else {
        format!(
            "Interrupted request, for context only (it is already in this transcript; \
             do not treat it as a new instruction): {context}"
        )
    };
    format!(
        "Your previous turn in this session was interrupted by a daemon restart and did \
         not finish. Review the conversation above, check what was already done, and \
         finish the remaining work. Do not repeat a step that already completed.\n\n\
         {CONTINUATION_MARKER}\n{quoted}"
    )
}

/// Resume every pending restart continuation after the startup sweep ran. Each
/// candidate waits on the turn limiter (daemon readiness does not) and is
/// rechecked under its session operation lease first: the record must still be
/// the one on file, its settled marker must be `interrupted` with the same
/// request id, and no newer turn may have been admitted.
pub(super) async fn continue_after_restart(
    state: AppState,
    pending: Vec<(ocean_core::SessionId, PendingContinuation)>,
) {
    for (core, record) in pending {
        submit(state.clone(), core, record).await;
    }
}

/// Admit one plain continuation through the ordinary turn path. A refusal is
/// left visible on the session (the sweep already settled it `interrupted` /
/// `daemon_restarted`) and in the log; nothing is retried.
async fn submit(state: AppState, core: ocean_core::SessionId, record: PendingContinuation) {
    // Queue behind the limiter instead of dropping: an earlier boot may have
    // left more interrupted turns than the current concurrency limit admits
    // at once, and their markers are already settled.
    let Ok(permit) = state.turn_limiter.clone().acquire_owned().await else {
        return;
    };
    let session_id = sdk_sid(core);
    let Ok(lease) = state.runtime.try_session_operation(core) else {
        tracing::info!(session = %session_id,
            "interrupted turn not continued: session busy at startup");
        return;
    };
    let owed = state.runtime.session_detail(core).is_ok_and(|detail| {
        detail.last_turn_status.as_deref() == Some("interrupted")
            && detail.durable_turn.as_ref().is_some_and(|marker| {
                marker.request_id == record.request_id && marker.finished_ms.is_some()
            })
    }) && state
        .runtime
        .clear_pending_continuation_with_lease(&lease, record.request_id)
        .is_ok();
    drop(lease);
    if !owed {
        tracing::info!(session = %session_id,
            "interrupted turn was already superseded; not continued");
        return;
    }
    // The interrupted turn's folder-as-agent is re-applied and revalidated by
    // ordinary admission under its original strictness. A non-strict agent
    // that no longer resolves would make admission silently drop its
    // instructions, tool allowlist and subprocess capabilities, so the turn
    // stays interrupted instead.
    if let Some(agent) = record.agent.as_deref() {
        if !record.agent_strict && matches!(crate::resolve_turn_agent(Some(agent), false), Ok(None))
        {
            tracing::warn!(session = %session_id, agent,
                "interrupted turn not continued: its named agent can no longer be resolved");
            return;
        }
    }
    let request = AgentTurnRequest {
        session_id: Some(session_id),
        prompt: continuation_prompt(&record.context, record.full_request),
        cwd: record.cwd,
        client_type: Some(CONTINUATION_CLIENT.to_string()),
        // The continuation inherits the session's own model pin and the
        // daemon's current permission posture: no model/role override, no
        // guidance, and no decision token, so a gated tool still waits for a
        // fresh operator decision. The interrupted turn's folder-as-agent is
        // re-applied under its original strictness (validated above).
        agent: record.agent,
        project_command: None,
        guidance: None,
        project_id: None,
        thinking_level: None,
        model_id: None,
        role: None,
        images: None,
        decision_token: None,
        require_named_agent: record.agent_strict,
        client_context: None,
        advisor: None,
    };
    let (status, Json(ack)) = crate::agent_turn_admission(state.clone(), request, permit).await;
    if status != axum::http::StatusCode::ACCEPTED {
        tracing::warn!(
            session = %session_id,
            status = status.as_u16(),
            error = ack.error.as_deref().unwrap_or(""),
            "interrupted turn could not be continued after restart"
        );
        return;
    }
    state.agent_events.emit(AgentTurnEvent::Extension {
        extension: "ocean.turn_continued".into(),
        payload: serde_json::json!({ "reason": "daemon_restarted" }),
        scope: Some(session_id),
    });
}
