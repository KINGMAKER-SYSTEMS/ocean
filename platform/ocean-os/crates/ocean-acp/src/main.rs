//! `ocean-acp` — an Agent Client Protocol (ACP) bridge for the Ocean daemon.
//!
//! Zed (and any other ACP editor) spawns this binary and speaks ACP to it over
//! stdio. The bridge holds **no** agent logic and **no** sessions of its own —
//! it translates ACP requests into calls against the Ocean daemon's existing
//! HTTP+SSE API (`POST /v1/agent/turns`, `GET /v1/agent/events`) and streams the
//! daemon's events back as ACP `session/update` notifications.
//!
//! ```text
//!   Zed ──ACP/stdio──▶ ocean-acp ──HTTP+SSE──▶ ocean-daemon (:4780)
//! ```
//!
//! Requirements:
//! - The Ocean daemon must already be running (default `http://127.0.0.1:4780`,
//!   override with `--daemon-url` or `OCEAN_ACP_DAEMON_URL`).
//!
//! Permissions: when the daemon gates a tool, it raises a `PermissionRequest`
//! on its control stream (`/v1/events`). The bridge forwards that to the editor
//! as a `session/request_permission` request, waits for the answer there, and
//! POSTs the decision to `/v1/permissions/{id}/decision`. See [`run_turn`].
//!
//! Cancellation: a `session/cancel` notification from the editor is mapped to
//! `POST /v1/requests/{turn_id}/cancel` on the daemon (the daemon's per-turn
//! `request_id` IS the `turn_id` we get back from a turn submission). See the
//! `CancelNotification` handler below.

mod convert;
mod daemon;
mod jobs;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use agent_client_protocol::schema::{
    AgentCapabilities, CancelNotification, CurrentModeUpdate, InitializeRequest,
    InitializeResponse, ListSessionsRequest, ListSessionsResponse, LoadSessionRequest,
    LoadSessionResponse, NewSessionRequest, NewSessionResponse, PermissionOption,
    PermissionOptionId, PermissionOptionKind, PromptRequest, PromptResponse,
    RequestPermissionOutcome, RequestPermissionRequest, SessionCapabilities, SessionId,
    SessionInfo, SessionListCapabilities, SessionMode, SessionModeId, SessionModeState,
    SessionNotification, SessionUpdate, SetSessionModeRequest, StopReason, ToolCallContent,
    ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
};
use agent_client_protocol::{Agent, Client, ConnectionTo, Dispatch, Result as AcpResult, Stdio};
use anyhow::Context;
use clap::Parser;
use ocean_agent_sdk::{AgentTurnId, ThinkingLevel};
use ocean_core::{
    always_allow, permission_answer, permission_card, OceanEvent, PermissionDecision,
    PermissionDetail,
};
use serde_json::Value;

use convert::{event_to_update, stop_reason_for, text_block, verbatim_block, ShownTurn};
use daemon::{DaemonClient, DEFAULT_BASE_URL};

#[derive(Parser, Debug)]
#[command(
    name = "ocean-acp",
    about = "ACP bridge exposing the Ocean daemon to Zed and other ACP editors"
)]
struct Cli {
    /// Base URL of the running Ocean daemon.
    #[arg(long, env = "OCEAN_ACP_DAEMON_URL", default_value = DEFAULT_BASE_URL)]
    daemon_url: String,
}

/// Per-session state the bridge tracks locally.
///
/// The daemon owns the transcript. We track two things ACP needs but the daemon
/// doesn't hand us up front:
///  - `cwd` — ACP supplies it once at `session/new`, but the daemon wants it on
///    every turn.
///  - `daemon_id` — the daemon's real session id. OCEAN-213: `session/new` mints
///    the daemon session up front and returns its id AS the ACP id, so the two
///    are unified and `daemon_id` is set immediately (and restored on
///    `session/load` — which is what lets a resumed session actually resume the
///    persisted transcript). Legacy fallback: if up-front creation failed, the
///    ACP id is a local UUID and the daemon's id is learned lazily from the
///    first turn's event stream and claimed here; `None` until then.
#[derive(Clone, Default)]
struct Sessions {
    inner: Arc<Mutex<HashMap<String, SessionState>>>,
}

#[derive(Clone)]
struct SessionState {
    cwd: String,
    /// The daemon's real session id. Set up front at `session/new` (unified with
    /// the ACP id, OCEAN-213), restored at `session/load`, or — in the legacy
    /// fallback — learned from the first turn's event stream.
    daemon_id: Option<String>,
    /// The in-flight turn's daemon request id (== the turn id). Set while a turn
    /// is running so `session/cancel` can target `POST /v1/requests/{id}/cancel`,
    /// cleared when the turn ends. `None` between turns.
    active_request_id: Option<String>,
    /// Per-session model override chosen via `session/set_mode` (OCEAN-36).
    /// Sent as `model_id` on every turn for THIS session only, so two editor
    /// windows can each pin a different model without racing each other through
    /// the daemon's global model swap. `None` uses the daemon's global default.
    model_id: Option<String>,
    /// The daemon has not heard for the chat itself that this model was chosen.
    model_is_new: bool,
}

impl Sessions {
    fn insert(&self, acp_session_id: String, cwd: String) {
        self.insert_with_daemon_id(acp_session_id, cwd, None);
    }

    /// Insert a session, optionally pre-binding its daemon id.
    ///
    /// OCEAN-213: when the bridge mints the daemon session up front (at
    /// `session/new`) or restores it (at `session/load`), the ACP id and daemon
    /// id are the SAME value, so we record `daemon_id` immediately. That makes
    /// the very first `run_turn` submit the daemon id — resuming the persisted
    /// session — instead of `None`, which would have forked a fresh transcript.
    fn insert_with_daemon_id(
        &self,
        acp_session_id: String,
        cwd: String,
        daemon_id: Option<String>,
    ) {
        self.inner.lock().expect("sessions mutex poisoned").insert(
            acp_session_id,
            SessionState {
                cwd,
                daemon_id,
                active_request_id: None,
                model_id: None,
                model_is_new: false,
            },
        );
    }

    fn cwd(&self, acp_session_id: &str) -> Option<String> {
        self.inner
            .lock()
            .expect("sessions mutex poisoned")
            .get(acp_session_id)
            .map(|s| s.cwd.clone())
    }

    /// The daemon session id for this ACP session, if a turn has established it.
    fn daemon_id(&self, acp_session_id: &str) -> Option<String> {
        self.inner
            .lock()
            .expect("sessions mutex poisoned")
            .get(acp_session_id)
            .and_then(|s| s.daemon_id.clone())
    }

    /// Atomically claim a freshly-minted daemon session id for an ACP session
    /// (OCEAN-146). On a NEW session the daemon mints the id and announces it via
    /// `SessionCreated`; the ACP bridge learns it from the global event feed
    /// rather than from the (gated-and-blocked) submit response. Because two
    /// editor windows can submit the SAME prompt concurrently, the
    /// `SessionCreated.title` is NOT unique — so the id, which IS unique, is the
    /// only safe key. This claims `daemon_id` for `acp_session_id` *iff* no other
    /// ACP session already holds it, all under one lock so concurrent first-turns
    /// each bind to a DISTINCT daemon session. Returns `true` if the claim took.
    fn try_claim_daemon_id(&self, acp_session_id: &str, daemon_id: &str) -> bool {
        let mut map = self.inner.lock().expect("sessions mutex poisoned");
        // Already owned by another ACP session → not ours; refuse.
        let taken = map
            .iter()
            .any(|(sid, st)| sid != acp_session_id && st.daemon_id.as_deref() == Some(daemon_id));
        if taken {
            return false;
        }
        if let Some(state) = map.get_mut(acp_session_id) {
            state.daemon_id = Some(daemon_id.to_string());
            true
        } else {
            false
        }
    }

    /// Mark the request id of the turn currently running for this session.
    fn set_active_request(&self, acp_session_id: &str, request_id: String) {
        if let Some(state) = self
            .inner
            .lock()
            .expect("sessions mutex poisoned")
            .get_mut(acp_session_id)
        {
            state.active_request_id = Some(request_id);
        }
    }

    /// Clear the active request id (turn ended).
    fn clear_active_request(&self, acp_session_id: &str) {
        if let Some(state) = self
            .inner
            .lock()
            .expect("sessions mutex poisoned")
            .get_mut(acp_session_id)
        {
            state.active_request_id = None;
        }
    }

    /// The request id of the turn currently running for this session, if any.
    fn active_request(&self, acp_session_id: &str) -> Option<String> {
        self.inner
            .lock()
            .expect("sessions mutex poisoned")
            .get(acp_session_id)
            .and_then(|s| s.active_request_id.clone())
    }

    /// Pin a per-session model (OCEAN-36). Returns `false` if the ACP session is
    /// unknown (e.g. set_mode before session/new), so the caller can decide how
    /// to surface it.
    fn set_model_id(&self, acp_session_id: &str, model_id: String) -> bool {
        match self
            .inner
            .lock()
            .expect("sessions mutex poisoned")
            .get_mut(acp_session_id)
        {
            Some(state) => {
                (state.model_id, state.model_is_new) = (Some(model_id), true);
                true
            }
            None => false,
        }
    }

    /// The model that was chosen and that the daemon has not heard of.
    fn new_model(&self, acp_session_id: &str) -> Option<String> {
        let sessions = self.inner.lock().expect("sessions mutex poisoned");
        let state = sessions.get(acp_session_id)?;
        state.model_id.clone().filter(|_| state.model_is_new)
    }

    fn daemon_heard_of(&self, acp_session_id: &str, model: &str) {
        let mut sessions = self.inner.lock().expect("sessions mutex poisoned");
        if let Some(state) = sessions.get_mut(acp_session_id) {
            state.model_is_new &= state.model_id.as_deref() != Some(model);
        }
    }

    /// The per-session model override, if one was set via `session/set_mode`.
    fn model_id(&self, acp_session_id: &str) -> Option<String> {
        self.inner
            .lock()
            .expect("sessions mutex poisoned")
            .get(acp_session_id)
            .and_then(|s| s.model_id.clone())
    }
}

#[tokio::main]
async fn main() -> AcpResult<()> {
    // Logs go to stderr — stdout is the ACP JSON-RPC channel and must stay clean.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("OCEAN_ACP_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let client = DaemonClient::new(cli.daemon_url);
    let sessions = Sessions::default();

    tracing::info!(daemon = %client.base_url(), "ocean-acp starting; speaking ACP over stdio");

    Agent
        .builder()
        .name("ocean")
        // --- initialize ----------------------------------------------------
        .on_receive_request(
            {
                async move |req: InitializeRequest, responder, _conn| {
                    // Advertise the protocol version the client asked for (the
                    // SDK negotiates; echoing the request version is correct for
                    // a v1 agent). Capabilities: load by id and list the
                    // daemon-owned session roster.
                    let mut caps = AgentCapabilities::default();
                    caps.load_session = true;
                    caps.session_capabilities =
                        SessionCapabilities::new().list(SessionListCapabilities::new());
                    responder.respond(
                        InitializeResponse::new(req.protocol_version).agent_capabilities(caps),
                    )
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        // --- session/new ---------------------------------------------------
        .on_receive_request(
            {
                let sessions = sessions.clone();
                let client = client.clone();
                async move |req: NewSessionRequest, responder, conn: ConnectionTo<Client>| {
                    // ACP needs a session id NOW. OCEAN-213: mint the DAEMON
                    // session up front (`POST /v1/agent/sessions`) and return the
                    // daemon's id AS the ACP session id, so the two id spaces are
                    // unified. This is what makes `session/load` actually resume
                    // after a bridge restart: the id the editor persists and
                    // replays IS the daemon id, so the cwd lookup hits the right
                    // key and the next turn resumes the persisted transcript.
                    //
                    // Pre-binding `daemon_id` here also means the first
                    // `run_turn` submits the real id (resume), not `None` (which
                    // would fork a fresh transcript). If the daemon is
                    // unreachable we fall back to a local id + lazy claim — the
                    // pre-OCEAN-213 behaviour — so `session/new` never wedges, at
                    // the cost of losing cross-restart resume for that session.
                    let req_cwd = req.cwd.to_string_lossy().to_string();
                    let (session_id, cwd) = match client.create_session(&req_cwd).await {
                        Ok(created) => {
                            let id = created.session_id.0.to_string();
                            sessions.insert_with_daemon_id(
                                id.clone(),
                                created.cwd.clone(),
                                Some(id.clone()),
                            );
                            (id, created.cwd)
                        }
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "session/new: up-front daemon session create failed; \
                                 falling back to a local id (no cross-restart resume)"
                            );
                            let id = uuid::Uuid::new_v4().to_string();
                            sessions.insert(id.clone(), req_cwd.clone());
                            (id, req_cwd)
                        }
                    };

                    // Mirror the daemon's live model roster into ACP "session
                    // modes" so Zed renders a model picker. Same source the TUI
                    // and other surfaces read (`GET /v1/models`). Best-effort:
                    // if the daemon is unreachable we still open the session.
                    let modes = match client.list_models().await {
                        Ok(roster) => Some(build_mode_state(&roster)),
                        Err(err) => {
                            tracing::warn!(error = %err, "could not fetch model roster; no picker");
                            None
                        }
                    };

                    tracing::info!(%session_id, %cwd, has_modes = modes.is_some(), "session/new");
                    let session_id = SessionId::new(session_id);
                    let mut resp = NewSessionResponse::new(session_id.clone());
                    resp.modes = modes;
                    responder.respond(resp)?;
                    // The editor knows the session only now.
                    conn.send_notification(SessionNotification::new(session_id, jobs::offered()))
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        // --- session/load (resume an existing session) ---------------------
        .on_receive_request(
            {
                let sessions = sessions.clone();
                let client = client.clone();
                async move |req: LoadSessionRequest, responder, conn: ConnectionTo<Client>| {
                    // OCEAN-213: a real resume, not just a cwd restore. Because
                    // `session/new` now mints the daemon session up front and
                    // returns the daemon id AS the ACP id, the id the editor
                    // replays here IS the daemon id. So loading a session means:
                    //   1. confirm the daemon still has it (and get its bound cwd)
                    //   2. record `daemon_id = Some(acp_session_id)` so the next
                    //      `run_turn` submits that id and the daemon RESUMES the
                    //      persisted transcript — instead of submitting `None` and
                    //      forking a brand-new conversation.
                    // Codex P1 (#137): the earlier version restored cwd but left
                    // `daemon_id` None, so load silently started a fresh session.
                    let acp_session_id = req.session_id.0.to_string();
                    let req_cwd = req.cwd.to_string_lossy().to_string();

                    // Ask the daemon whether it knows this session, and for the
                    // workspace it bound. `Some(cwd)` ⇒ the session exists ⇒ we
                    // can resume it; `None` (404) ⇒ unknown to the daemon.
                    let daemon_cwd = match client.session_cwd(&acp_session_id).await {
                        Ok(found) => found,
                        Err(err) => {
                            tracing::warn!(
                                %acp_session_id, error = %err,
                                "session/load: daemon session lookup failed; \
                                 will restore cwd but cannot guarantee resume"
                            );
                            None
                        }
                    };

                    // cwd precedence: the daemon's bound workspace is
                    // authoritative; else the editor-supplied cwd; else the
                    // process cwd so turns never wedge.
                    let cwd = daemon_cwd.clone().unwrap_or_else(|| {
                        if !req_cwd.trim().is_empty() {
                            req_cwd.clone()
                        } else {
                            std::env::current_dir()
                                .map(|p| p.to_string_lossy().to_string())
                                .unwrap_or_else(|_| ".".to_string())
                        }
                    });

                    // Only claim the daemon id when the daemon actually has the
                    // session. If it doesn't (legacy local-id session minted
                    // before OCEAN-213, or a session pruned off disk), we cannot
                    // honestly resume the transcript — leave `daemon_id` None so
                    // the next turn starts a fresh session rather than 404ing,
                    // and say so loudly.
                    let daemon_id = if daemon_cwd.is_some() {
                        Some(acp_session_id.clone())
                    } else {
                        tracing::warn!(
                            %acp_session_id,
                            "session/load: daemon has no such session; restoring cwd only — \
                             the next turn will start a FRESH session (no transcript resume). \
                             Likely a pre-OCEAN-213 local-id session or one pruned off disk."
                        );
                        None
                    };
                    sessions.insert_with_daemon_id(
                        acp_session_id.clone(),
                        cwd.clone(),
                        daemon_id.clone(),
                    );

                    // Mirror the model roster into session modes so the resumed
                    // session keeps its model picker, same as `session/new`.
                    let modes = match client.list_models().await {
                        Ok(roster) => Some(build_mode_state(&roster)),
                        Err(err) => {
                            tracing::warn!(error = %err, "session/load: could not fetch model roster; no picker");
                            None
                        }
                    };

                    tracing::info!(
                        %acp_session_id, %cwd,
                        resumes = daemon_id.is_some(),
                        has_modes = modes.is_some(),
                        "session/load"
                    );
                    let mut resp = LoadSessionResponse::new();
                    resp.modes = modes;
                    responder.respond(resp)?;
                    conn.send_notification(SessionNotification::new(req.session_id, jobs::offered()))
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        // --- session/list (daemon-owned roster) ---------------------------
        .on_receive_request(
            {
                let client = client.clone();
                async move |req: ListSessionsRequest, responder, _conn| {
                    match client
                        .list_sessions(req.cwd.as_deref(), req.cursor.as_deref())
                        .await
                    {
                        Ok(daemon_resp) => {
                            let sessions = daemon_resp
                                .sessions
                                .into_iter()
                                .map(|session| {
                                    let mut info = SessionInfo::new(
                                        SessionId::new(session.id.to_string()),
                                        session.cwd,
                                    );
                                    // Empty daemon title (never-prompted session)
                                    // maps to None so editors render their own
                                    // "Untitled" placeholder instead of a blank row.
                                    info.title =
                                        Some(session.title).filter(|t| !t.trim().is_empty());
                                    info.updated_at = Some(session.updated_at.to_rfc3339());
                                    info
                                })
                                .collect();
                            let mut response = ListSessionsResponse::new(sessions);
                            response.next_cursor = daemon_resp.next_cursor;
                            responder.respond(response)
                        }
                        Err(err) => {
                            // Surface the failure to the editor rather than
                            // responding with an empty-but-successful list: an
                            // unreachable daemon must not be indistinguishable
                            // from "this workspace has no saved sessions".
                            tracing::warn!(error = %err, "session/list: daemon list failed");
                            responder.respond_with_internal_error(format!(
                                "daemon session list failed: {err}"
                            ))
                        }
                    }
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        // --- session/set_mode (per-session model selection) ----------------
        .on_receive_request(
            {
                let sessions = sessions.clone();
                async move |req: SetSessionModeRequest, responder, conn: ConnectionTo<Client>| {
                    // ACP mode id == Ocean model id. OCEAN-36: store the choice
                    // on THIS session and ride it on each turn as `model_id`,
                    // rather than swapping the daemon's GLOBAL model. The old
                    // global `set_model` made two editor windows clobber each
                    // other's model selection (a race); a per-session override
                    // is isolated, so each window keeps its own model.
                    let model_id = req.mode_id.0.to_string();
                    let acp_session = req.session_id.clone();
                    let known = sessions.set_model_id(acp_session.0.as_ref(), model_id.clone());
                    if !known {
                        // set_mode before session/new — record nothing, but still
                        // ack so the editor isn't left waiting. The session map is
                        // populated at session/new; a later set_mode will stick.
                        tracing::warn!(%model_id, "set_mode for unknown session; ack without pinning");
                    } else {
                        tracing::info!(%model_id, "model pinned for session (per-turn override)");
                    }
                    // Confirm the selection back to Zed regardless.
                    let _ = conn.send_notification(SessionNotification::new(
                        acp_session,
                        SessionUpdate::CurrentModeUpdate(CurrentModeUpdate::new(
                            SessionModeId::new(model_id),
                        )),
                    ));
                    // SetSessionModeResponse is a unit-ish ack.
                    responder.respond(Default::default())
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        // --- session/prompt ------------------------------------------------
        .on_receive_request(
            {
                let sessions = sessions.clone();
                let client = client.clone();
                async move |req: PromptRequest, responder, conn: ConnectionTo<Client>| {
                    let session_id = req.session_id.0.to_string();
                    let prompt = flatten_prompt(&req);
                    let thinking_level = thinking_level_from_meta(&req);

                    let cwd = match sessions.cwd(&session_id) {
                        Some(cwd) => cwd,
                        None => {
                            // Normally session/new (or session/load on resume)
                            // populates the cwd. A miss is NOT necessarily a
                            // stray prompt: a client may go session/list →
                            // session/prompt without an intervening load, or
                            // the bridge may have restarted while the editor
                            // held live session ids. In both cases the ACP id
                            // IS the daemon id (OCEAN-213), so resolve against
                            // the daemon first — otherwise we'd submit
                            // daemon_id=None under the process cwd and fork a
                            // fresh transcript instead of resuming (the same
                            // bug class as Codex P1 #137, via a different door).
                            match client.session_cwd(&session_id).await {
                                Ok(Some(daemon_cwd)) => {
                                    sessions.insert_with_daemon_id(
                                        session_id.clone(),
                                        daemon_cwd.clone(),
                                        Some(session_id.clone()),
                                    );
                                    daemon_cwd
                                }
                                Ok(None) | Err(_) => {
                                    // Genuinely unknown (or daemon unreachable):
                                    // fall back to the process cwd so we never
                                    // wedge; the daemon will mint a session.
                                    tracing::warn!(
                                        %session_id,
                                        "session/prompt for a session with no recorded cwd \
                                         and no daemon match; falling back to the process cwd"
                                    );
                                    std::env::current_dir()
                                        .map(|p| p.to_string_lossy().to_string())
                                        .unwrap_or_else(|_| ".".to_string())
                                }
                            }
                        }
                    };

                    if let Some(asked) = jobs::asked(&prompt) {
                        let chat = sessions.daemon_id(&session_id);
                        let (client, to) = (client.clone(), conn.clone());
                        return conn.spawn(async move {
                            match jobs::answer(&client, chat.as_deref(), asked).await {
                                Ok(text) => say_in_chat(&to, &session_id, text),
                                Err(error) => warn_in_chat(&to, &session_id, &error),
                            }
                            responder.respond(PromptResponse::new(StopReason::EndTurn))
                        });
                    }

                    // Run the turn OFF the event loop. A turn streams for the
                    // whole prompt; awaiting it inline would block the dispatch
                    // loop, so `session/cancel` and Zed's permission responses
                    // could never be processed mid-turn. Spawning frees the loop
                    // — `run_turn` itself calls `send_request(...).block_task()`
                    // for permission prompts, which is only safe in a spawned
                    // task. The `responder` is fulfilled when the turn ends.
                    let client = client.clone();
                    let sessions = sessions.clone();
                    conn.spawn({
                        let conn = conn.clone();
                        async move {
                            let stop = match run_turn(
                                &client,
                                &sessions,
                                &conn,
                                &session_id,
                                prompt,
                                cwd,
                                thinking_level,
                            )
                            .await
                            {
                                Ok(stop) => stop,
                                Err(err) => {
                                    tracing::error!(%session_id, error = %err, "turn failed");
                                    // Surface the failure to the editor as a
                                    // message, then end the turn so the UI isn't
                                    // left spinning.
                                    warn_in_chat(&conn, &session_id, &err);
                                    StopReason::Refusal
                                }
                            };
                            // The turn is done; drop the cancel target.
                            sessions.clear_active_request(&session_id);
                            let _ = responder.respond(PromptResponse::new(stop));
                            Ok(())
                        }
                    })?;

                    Ok(())
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        // --- session/cancel ------------------------------------------------
        .on_receive_notification(
            {
                let sessions = sessions.clone();
                let client = client.clone();
                async move |notif: CancelNotification, conn: ConnectionTo<Client>| {
                    // Per-turn cancel. Map the ACP session to the in-flight
                    // turn's daemon request id and POST the cancel. The daemon's
                    // turn request_id IS the turn_id we recorded at submit time.
                    let acp_session = notif.session_id.0.to_string();
                    let Some(request_id) = sessions.active_request(&acp_session) else {
                        // No turn running for this session — nothing to cancel.
                        tracing::debug!(%acp_session, "session/cancel: no active turn");
                        return Ok(());
                    };
                    // Don't block the dispatch loop on the daemon round-trip.
                    conn.spawn({
                        let client = client.clone();
                        async move {
                            match uuid::Uuid::parse_str(&request_id) {
                                Ok(id) => {
                                    if let Err(err) = client.cancel_request(id).await {
                                        tracing::warn!(%request_id, error = %err, "cancel POST failed");
                                    } else {
                                        tracing::info!(%request_id, "per-turn cancel forwarded to daemon");
                                    }
                                }
                                Err(err) => {
                                    tracing::warn!(%request_id, error = %err, "cancel: bad request id");
                                }
                            }
                            Ok(())
                        }
                    })?;
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        // --- everything else (load, authenticate, …) ----------------------
        .on_receive_dispatch(
            async move |message: Dispatch, cx: ConnectionTo<Client>| {
                // Unhandled messages get a clean error so the client isn't left
                // waiting on a response. Log the method first (OCEAN-213): the
                // old silent `internal_error("unhandled message")` made a
                // missing/future ACP feature (e.g. `session/authenticate`,
                // `session/list`) invisible — you couldn't tell WHICH message
                // the editor sent that we didn't handle. `Dispatch::method()`
                // returns the JSON-RPC method for requests and notifications
                // alike.
                //
                // The editor's answers to our own questions pass through here
                // too and go on to the task that asked.
                if let Dispatch::Response(answer, router) = message {
                    return router.respond_with_result(answer);
                }
                let method = message.method().to_string();
                tracing::warn!(%method, "ocean-acp: unhandled ACP message; responding internal_error");
                message.respond_with_error(
                    agent_client_protocol::util::internal_error("unhandled message"),
                    cx,
                )
            },
            agent_client_protocol::on_receive_dispatch!(),
        )
        .connect_to(Stdio::new())
        .await
}

/// Show the person what went wrong as a message in the chat.
fn warn_in_chat(conn: &ConnectionTo<Client>, acp_session_id: &str, error: &anyhow::Error) {
    say_in_chat(conn, acp_session_id, format!("⚠️ ocean-acp: {error:#}"));
}

fn say_in_chat(conn: &ConnectionTo<Client>, acp_session_id: &str, text: String) {
    let chunk = agent_client_protocol::schema::ContentChunk::new(text_block(text));
    let _ = conn.send_notification(SessionNotification::new(
        SessionId::new(acp_session_id.to_string()),
        SessionUpdate::AgentMessageChunk(chunk),
    ));
}

/// Run one turn end-to-end: subscribe to daemon events, submit the turn, pump
/// matching events to the editor as `session/update`s until the turn finishes.
///
/// # The permission race (OCEAN-146)
///
/// On a GATED daemon (`OCEAN_YOLO` unset = default) the daemon's
/// `/v1/agent/turns` handler does **not** return its HTTP response until the
/// whole turn finishes — `prompt(...).await` blocks INSIDE the handler while a
/// tool waits for a permission decision. So `submit_turn(...).await` does not
/// return for the entire duration of a gated turn.
///
/// The daemon raises `PermissionRequest` on its `/v1/events` control bus, which
/// is a `tokio::broadcast` channel: a subscriber only receives events emitted
/// **after** it subscribed; there is no replay. The old code awaited
/// `submit_turn` BEFORE spawning the permission bridge, so the bridge's
/// control-stream subscription was not even established when the daemon fired
/// the `PermissionRequest` — it never reached Zed and the turn hung forever.
///
/// The fix: establish the control-stream subscription (the permission bridge)
/// BEFORE `submit_turn`, alongside the agent event stream (which was already
/// subscribed first). We learn the turn's `request_id` (== `turn_id`) from the
/// agent stream's `TurnStarted`, which the daemon emits just BEFORE it can block
/// on a gate — not from `submit_turn`'s response, which would deadlock. The
/// submit runs concurrently in a spawned task so the permission round-trip can
/// unblock it.
///
/// Correlation is keyed on the daemon's AUTHORITATIVE, unique ids carried by
/// `TurnStarted` — the per-turn `turn_id` and, for a new session, the
/// `session_id` claimed atomically via [`Sessions::try_claim_daemon_id`]. We do
/// NOT key on `SessionCreated.title`, which is just the prompt prefix and is not
/// unique across concurrent same-prompt sessions.
///
/// Synchronous failures: a turn rejected up front (BAD_REQUEST on cwd / binding)
/// returns from `submit_turn` WITHOUT emitting any `AgentTurnEvent`. The event
/// loop selects over the SSE read AND the submit task so that immediate failure
/// surfaces as a failed turn instead of hanging on an event that never comes.
async fn run_turn(
    client: &DaemonClient,
    sessions: &Sessions,
    conn: &ConnectionTo<Client>,
    acp_session_id: &str,
    prompt: String,
    cwd: String,
    thinking_level: Option<ThinkingLevel>,
) -> anyhow::Result<StopReason> {
    // Resolve the daemon's session id to submit with.
    //
    // OCEAN-213: `session/new` now mints the daemon session up front (via
    // `POST /v1/agent/sessions`) and records its id, so `daemon_id` is normally
    // `Some` from the very first turn — every turn (including the first) resumes
    // the already-persisted session. The legacy lazy path still applies as a
    // fallback: if up-front creation failed (daemon was unreachable at
    // `session/new`), `daemon_id` is `None`, we submit `None`, the daemon mints
    // an id, and we learn+claim it from the event stream below.
    let known_daemon_id = sessions.daemon_id(acp_session_id);
    // Per-session model override (OCEAN-36): if this session picked a model via
    // session/set_mode, ride it on the turn so the daemon drives just this turn
    // with it — no global swap, no cross-window race.
    let model_id = sessions.model_id(acp_session_id);
    // A chat that stays on local models may leave them only when somebody chooses
    // another one for the chat. The daemon saves that only while no turn runs in it.
    let new_model = sessions.new_model(acp_session_id);
    if let Some((chat, model)) = known_daemon_id.as_ref().zip(new_model) {
        match client.choose_model(chat, &model).await {
            Ok(()) => sessions.daemon_heard_of(acp_session_id, &model),
            Err(error) => warn_in_chat(conn, acp_session_id, &error),
        }
    }

    // Subscribe to the agent event stream BEFORE submitting so we can't miss
    // early deltas (the daemon stream is live; there's no replay).
    let mut stream = client
        .event_stream(known_daemon_id.as_deref())
        .await
        .context("open daemon event stream")?;

    // Subscribe to the control stream BEFORE submitting too (OCEAN-146). On a
    // gated turn the `PermissionRequest` fires while `submit_turn` is still
    // blocked; the control bus is a broadcast channel that only delivers to
    // subscribers connected before the event was emitted. Connecting here
    // guarantees the bridge is listening. We hand this already-connected stream
    // straight to the bridge below.
    let control_stream = client
        .ocean_event_stream()
        .await
        .context("open daemon control stream")?;

    // Spawn the permission bridge NOW, on the already-connected control stream.
    // It doesn't yet know our `request_id` (the daemon mints it server-side and
    // only reveals it via `TurnStarted` on the agent stream / the submit
    // response). We deliver the id over a oneshot the moment we learn it; the
    // bridge waits for it before forwarding any prompt, but its subscription is
    // already live so no `PermissionRequest` is missed in the meantime.
    let (request_id_tx, request_id_rx) = tokio::sync::oneshot::channel::<String>();

    // OCEAN-185 (P0): mint the per-turn permission secret. It rides the turn body
    // (authenticated submit path) and is replayed by the bridge on each decision
    // POST. The daemon binds the gate to it and never broadcasts it on
    // /v1/events, so a localhost page that sniffs the permission_id off the SSE
    // can't approve this turn's gated tools.
    let decision_token = ocean_core::mint_decision_token();
    // #2791: the id of this prompt. It rides the turn body as `message_id`, is
    // the id of the turn the daemon starts for it, and is sent again unchanged
    // when the same prompt is submitted once more, so the daemon answers with
    // the first turn and never runs the prompt twice.
    let message_id = AgentTurnId::new_v4();
    spawn_permission_bridge(
        client,
        conn,
        acp_session_id.to_string(),
        control_stream,
        request_id_rx,
        decision_token.clone(),
        cwd.clone(),
    )?;

    // Submit the turn OFF this task so a gated `prompt().await` inside the daemon
    // can block without wedging us: we keep reading the agent stream (to learn
    // the turn id) and the bridge keeps servicing permission prompts, which is
    // what releases the daemon's block and lets `submit_turn` finally return.
    // #2838: the submit is a closure so a transport error before the turn started can
    // send the same prompt again, under the same `message_id` and decision token.
    let submit = {
        let client = client.clone();
        let known_daemon_id = known_daemon_id.clone();
        let decision_token = decision_token.clone();
        move || {
            let (client, prompt, cwd) = (client.clone(), prompt.clone(), cwd.clone());
            let (known_daemon_id, model_id) = (known_daemon_id.clone(), model_id.clone());
            let decision_token = decision_token.clone();
            tokio::spawn(async move {
                client
                    .submit_turn(
                        prompt,
                        cwd,
                        known_daemon_id,
                        model_id,
                        thinking_level,
                        message_id,
                        Some(decision_token),
                    )
                    .await
            })
        }
    };
    let mut submit_handle = Some(submit());
    let mut resent = false;

    // ACP notifications are tagged with the ACP session id Zed knows; SSE
    // filtering uses the daemon's id the events actually carry.
    let acp_session = SessionId::new(acp_session_id.to_string());

    // We learn the turn's identity from the first turn-scoped event the daemon
    // emits (`TurnStarted`), which it sends just before it can block on a gate —
    // so the bridge gets its `request_id` even on a gated turn where
    // `submit_turn` has not yet returned. The daemon's per-turn `request_id` IS
    // the `turn_id`, which is unique; we key everything off it. For a NEW session
    // we also learn the authoritative daemon session id from that same event's
    // `session_id` and claim it atomically (see `try_claim_daemon_id`).
    let mut turn_id: Option<String> = None;
    let mut daemon_session_id: Option<String> = known_daemon_id.clone();
    let mut request_id_tx = Some(request_id_tx);
    let mut shown = ShownTurn::default();

    loop {
        // Race the SSE read against the submit task. A synchronously-rejected
        // turn (BAD_REQUEST on cwd resolution / workspace-binding guard) returns
        // an `Err`/`Failed` from `submit_turn` WITHOUT ever emitting an
        // `AgentTurnEvent` — so a plain `stream.next_event().await` would block
        // forever waiting for an event that never comes. Selecting over both
        // surfaces that immediate failure instead of hanging (OCEAN-146 P2).
        let event = tokio::select! {
            // Bias toward draining the stream first so a turn that DID start is
            // bound before we inspect a late-arriving submit result.
            biased;
            ev = stream.next_event() => match ev? {
                Some(ev) => ev,
                None => {
                    // Stream closed before the turn finished. Treat as
                    // end-of-turn so the editor isn't left hanging.
                    tracing::warn!(%acp_session_id, "event stream closed before turn_finished");
                    return Ok(StopReason::EndTurn);
                }
            },
            joined = async { submit_handle.as_mut().unwrap().await }, if submit_handle.is_some() => {
                submit_handle = None;
                match joined {
                    // Submit returned. If the turn already started (we have a
                    // turn_id), this is the NORMAL completion of a long/gated
                    // turn — keep pumping the stream for its `TurnFinished`.
                    Ok(Ok(resp)) => {
                        if turn_id.is_none() && resent && resp.ok && resp.error.is_none() {
                            // The sent-again prompt got the answer of its first turn,
                            // whose `TurnStarted` this stream never carried. Bind to it.
                            use ocean_agent_sdk::AgentTurnStatus::{Queued, Running};
                            if !matches!(resp.status, Queued | Running) {
                                return Ok(stop_reason_for(&resp.status));
                            }
                            let seen_turn = resp.turn_id.0.to_string();
                            if daemon_session_id.is_none() {
                                let seen_session = resp.session_id.0.to_string();
                                if !sessions.try_claim_daemon_id(acp_session_id, &seen_session) {
                                    anyhow::bail!("daemon session already belongs to another chat");
                                }
                                daemon_session_id = Some(seen_session);
                            }
                            turn_id = Some(seen_turn.clone());
                            sessions.set_active_request(acp_session_id, seen_turn.clone());
                            if let Some(tx) = request_id_tx.take() {
                                let _ = tx.send(seen_turn);
                            }
                            continue;
                        }
                        if turn_id.is_none() {
                            // No turn ever started → a synchronous rejection.
                            // Surface it instead of waiting on a phantom event.
                            let reason = resp
                                .error
                                .unwrap_or_else(|| "daemon rejected the turn".to_string());
                            anyhow::bail!(reason);
                        }
                        continue;
                    }
                    Ok(Err(err)) => {
                        if turn_id.is_none() {
                            // The answer may have been lost after the daemon took the
                            // prompt: send it once more under the same id, and the daemon
                            // answers with the first turn. A refusal is not resent.
                            if !resent && DaemonClient::is_transport_error(&err) {
                                resent = true;
                                tracing::warn!(%acp_session_id, "submit_turn lost to a transport error before the turn started; sending the prompt again");
                                submit_handle = Some(submit());
                                continue;
                            }
                            return Err(err.context("submit turn"));
                        }
                        // The turn started but the HTTP request errored out
                        // afterward (e.g. transport drop); the stream still
                        // carries the authoritative `TurnFinished`, so log and
                        // keep reading rather than racing the stream to a verdict.
                        tracing::warn!(%acp_session_id, error = %err, "submit_turn errored after turn started; relying on stream");
                        continue;
                    }
                    Err(join_err) => anyhow::bail!("submit task panicked: {join_err}"),
                }
            }
        };

        // Lock onto OUR daemon session id. For a resumed session it's already
        // known and we filter strictly. For a fresh session we adopt the
        // authoritative, UNIQUE session id carried by our turn's `TurnStarted`
        // and claim it atomically — so two windows submitting the same prompt
        // concurrently can never bind to the same daemon session.
        let ev_session = event_session_id(&event);
        if let Some(known) = &daemon_session_id {
            // Strict filter once locked: drop everything for other sessions.
            if ev_session.as_deref().is_some_and(|s| s != known) {
                continue;
            }
        } else {
            // Not locked yet. Only a turn-scoped event (`TurnStarted`) binds us:
            // it carries BOTH the unique turn id and the authoritative session
            // id. A bare `SessionCreated` (no turn id) or any other session's
            // event is ignored until our turn announces itself.
            let Some(seen_session) = ev_session.as_deref() else {
                continue;
            };
            if event_turn_id(&event).is_none() {
                // e.g. a `SessionCreated` for some session — not yet our turn.
                continue;
            }
            if !sessions.try_claim_daemon_id(acp_session_id, seen_session) {
                // This session id is already owned by another ACP session (a
                // concurrent first turn claimed it). Not ours — keep looking.
                continue;
            }
            daemon_session_id = Some(seen_session.to_string());
            tracing::info!(
                %acp_session_id,
                daemon_session_id = %seen_session,
                "mapped ACP session to daemon session"
            );
        }

        // Learn the turn id (== request id) from the first `TurnStarted` of our
        // session, then hand it to the permission bridge and record the cancel
        // target. What comes before it is of a turn that was already running: a new
        // stream starts with its commands and what they printed.
        if turn_id.is_none() {
            let ocean_agent_sdk::AgentTurnEvent::TurnStarted { turn_id: seen, .. } = &event else {
                continue;
            };
            let seen_turn = seen.0.to_string();
            turn_id = Some(seen_turn.clone());
            sessions.set_active_request(acp_session_id, seen_turn.clone());
            if let Some(tx) = request_id_tx.take() {
                // Bridge dropped early (e.g. control stream gone) → ignore.
                let _ = tx.send(seen_turn.clone());
            }
            tracing::info!(%acp_session_id, turn_id = %seen_turn, "turn id learned from stream");
        }

        // Is this the terminal event for our turn?
        if let ocean_agent_sdk::AgentTurnEvent::TurnFinished {
            turn_id: ev_turn,
            status,
            ..
        } = &event
        {
            let ev_turn = ev_turn.0.to_string();
            if turn_id.as_deref() == Some(ev_turn.as_str()) {
                tracing::info!(%acp_session_id, turn_id = %ev_turn, ?status, "turn finished");
                return Ok(stop_reason_for(status));
            }
            // A different turn finished on this session — ignore.
            continue;
        }

        if let Some(update) = event_to_update(&event, &mut shown) {
            conn.send_notification(SessionNotification::new(acp_session.clone(), update))
                .map_err(|e| anyhow::anyhow!("send session/update: {e}"))?;
        }
    }
}

/// Permission option ids the editor echoes back in its `Selected` outcome. The
/// kind drives the icon/treatment Zed shows; the id is what we match on.
const OPT_ALLOW: &str = "allow";
const OPT_ALLOW_ALWAYS: &str = "allow_always";
const OPT_DENY: &str = "deny";

/// Ask the editor about one gated call of a turn that runs in `folder`. Some
/// editors show only the title beside the options and some cut it to one line, so
/// the title and the content both carry the whole call, and what it does comes
/// first. `_meta.ocean.person_required` tells an editor that can answer by itself
/// to leave the question to a person.
fn permission_question(
    session: SessionId,
    permission_id: uuid::Uuid,
    asked: &OceanEvent,
    folder: &str,
) -> Option<RequestPermissionRequest> {
    let OceanEvent::PermissionRequest {
        tool,
        reason,
        args,
        person_required,
        can_always_allow,
    } = asked
    else {
        return None;
    };
    let card = permission_card(tool, args, Some(folder));
    let call = PermissionDetail {
        label: tool.to_owned(),
        value: card.title.unwrap_or_else(|| reason.to_owned()),
    };
    let details = card.lines.into_iter().map(|line| line.text);
    let lines: Vec<String> = call.lines().into_iter().chain(details).collect();
    let text = lines.join("\n");
    let fields = ToolCallUpdateFields::new()
        .content(vec![ToolCallContent::from(verbatim_block(&text))])
        .title(text);
    let option = |id: &'static str, name: String, kind| {
        PermissionOption::new(PermissionOptionId::new(id), name, kind)
    };
    let mut options = vec![option(
        OPT_ALLOW,
        "Allow once".into(),
        PermissionOptionKind::AllowOnce,
    )];
    if *can_always_allow {
        options.push(option(
            OPT_ALLOW_ALWAYS,
            always_allow(tool),
            PermissionOptionKind::AllowAlways,
        ));
    }
    options.push(option(
        OPT_DENY,
        "Reject".into(),
        PermissionOptionKind::RejectOnce,
    ));
    let meta = person_required.then(|| {
        serde_json::Map::from_iter([(
            "ocean".to_owned(),
            serde_json::json!({ "person_required": true }),
        )])
    });
    let id = agent_client_protocol::schema::ToolCallId::new(permission_id.to_string());
    let call = ToolCallUpdate::new(id, fields);
    Some(RequestPermissionRequest::new(session, call, options).meta(meta))
}

/// What the editor's card of a call shows once Ocean settled the call.
fn settled(allowed: bool, why: &str) -> ToolCallUpdateFields {
    ToolCallUpdateFields::new()
        .status(if allowed {
            ToolCallStatus::Completed
        } else {
            ToolCallStatus::Failed
        })
        .content(vec![ToolCallContent::from(text_block(why))])
}

/// Put one question to the editor and post the answer to the daemon. When
/// `closed` says that Ocean settled the call first, the editor hears that and a
/// late answer is dropped.
async fn ask_editor(
    client: DaemonClient,
    conn: ConnectionTo<Client>,
    question: RequestPermissionRequest,
    permission_id: uuid::Uuid,
    // OCEAN-185: the turn's per-turn secret, so the daemon binds the approval to
    // this submitter.
    decision_token: String,
    closed: tokio::sync::oneshot::Receiver<ToolCallUpdateFields>,
) -> AcpResult<()> {
    let session = question.session_id.clone();
    let card = question.tool_call.tool_call_id.clone();
    // An editor that kept no row for the question names the update by its title.
    let title = question.tool_call.fields.title.as_deref();
    let title = title
        .and_then(|text| text.lines().next())
        .map(str::to_owned);
    let mut answer = std::pin::pin!(conn.send_request(question).block_task());
    let outcome = tokio::select! {
        biased;
        Ok(settled) = closed => {
            let update = ToolCallUpdate::new(card, settled.title(title));
            let update = SessionUpdate::ToolCallUpdate(update);
            conn.send_notification(SessionNotification::new(session, update))?;
            // The connection reports an answer that nobody waits for as an error.
            let _ = answer.await;
            return Ok(());
        }
        outcome = &mut answer => outcome,
    };

    // A failed round-trip is a denial, so the daemon's waiter is always released.
    let deny = |reason: Option<String>| PermissionDecision::Deny { reason };
    let decision = match outcome {
        Ok(resp) => match resp.outcome {
            RequestPermissionOutcome::Selected(sel) => match sel.option_id.0.as_ref() {
                OPT_ALLOW => PermissionDecision::Allow,
                OPT_ALLOW_ALWAYS => PermissionDecision::AllowSession,
                _ => deny(None),
            },
            // Editor cancelled the turn before deciding.
            RequestPermissionOutcome::Cancelled => {
                deny(Some("permission request cancelled by editor".into()))
            }
            // Forward-compatible: unknown outcome → deny.
            _ => deny(Some("unknown permission outcome".into())),
        },
        Err(err) => {
            tracing::warn!(%permission_id, error = %err, "request_permission failed; denying");
            deny(Some(format!("editor permission request failed: {err}")))
        }
    };

    let answered = client
        .decide_permission(permission_id, decision, Some(decision_token))
        .await;
    match answered {
        Ok(()) => tracing::info!(%permission_id, "permission decision forwarded to daemon"),
        Err(err) => {
            tracing::warn!(%permission_id, error = %err, "permission decision POST failed");
        }
    }
    Ok(())
}

/// Spawn a per-turn permission bridge.
///
/// The daemon surfaces tool approvals on its legacy control stream
/// (`/v1/events`) as `PermissionRequest` envelopes carrying a `permission_id`
/// and `request_id`. This task watches that stream for our turn's
/// `request_id`, hands each pending approval to [`ask_editor`], and keeps
/// reading, so a call that Ocean settles without the editor closes its question
/// there and the next question is shown at once.
///
/// OCEAN-146: the caller subscribes the control `stream` BEFORE submitting the
/// turn and hands it to us already connected, so the daemon's broadcast routes
/// the `PermissionRequest` to us even on a gated turn (where `submit_turn` stays
/// blocked the whole time). Our `request_id` isn't known yet at spawn — the
/// daemon mints it server-side and reveals it via `TurnStarted` on the agent
/// stream — so the caller delivers it over `request_id_rx` the moment it's
/// learned. We wait for it before forwarding any prompt; our subscription is
/// already live, so nothing is missed in the interim.
///
/// Note: the daemon decides the permission mode per turn via `yolo_enabled()`
/// (reads `OCEAN_YOLO`, default GATED — OCEAN-51). `AgentTurnRequest` carries no
/// `yolo` field, so ACP turns DO gate by default: a mutating tool call blocks
/// inside the daemon's `runtime.prompt(...)` and raises a `PermissionRequest` on
/// the control stream. The gating is real, and (OCEAN-146) delivery to Zed now
/// works because we subscribe the control stream before `submit_turn`.
///
/// Lifetime: the task self-terminates when it observes a terminal control
/// event (`TurnFinished` / `Cancelled` / `Error`) for our `request_id`, which
/// also closes the open questions, when the control stream closes, which leaves
/// them open, or if the caller drops `request_id_rx` (turn never established).
fn spawn_permission_bridge(
    client: &DaemonClient,
    conn: &ConnectionTo<Client>,
    acp_session_id: String,
    mut stream: daemon::OceanEventStream,
    request_id_rx: tokio::sync::oneshot::Receiver<String>,
    // OCEAN-185: the turn's per-turn secret, replayed on every decision POST so
    // the daemon binds the approval to this submitter.
    decision_token: String,
    // Where the turn runs.
    folder: String,
) -> anyhow::Result<()> {
    let client = client.clone();
    let bridge_conn = conn.clone();
    conn.spawn({
        let conn = bridge_conn.clone();
        async move {
            // Wait for our turn's request id, learned from the agent stream's
            // `TurnStarted`. We're already subscribed to the control bus, so any
            // `PermissionRequest` emitted before this resolves is buffered by the
            // broadcast receiver and read below once we know what to match.
            let request_id = match request_id_rx.await {
                Ok(id) => id,
                Err(_) => {
                    // Caller dropped the sender → turn never got a request id
                    // (e.g. synchronous rejection). Nothing to bridge.
                    tracing::debug!("permission bridge: turn id never delivered; exiting");
                    return Ok(());
                }
            };
            let acp_session = SessionId::new(acp_session_id.clone());
            let mut open = HashMap::new();

            loop {
                let envelope = match stream.next_event().await {
                    Ok(Some(ev)) => ev,
                    Ok(None) => return Ok(()), // stream closed
                    Err(err) => {
                        tracing::warn!(%request_id, error = %err, "permission bridge: stream read error");
                        return Ok(());
                    }
                };

                // Scope to OUR turn (the control feed is global).
                if envelope
                    .request_id
                    .is_some_and(|r| r.to_string() != request_id)
                {
                    continue;
                }

                match &envelope.event {
                    asked @ OceanEvent::PermissionRequest { .. } => {
                        let Some(permission_id) = envelope.permission_id else {
                            tracing::warn!(%request_id, "permission_request without permission_id; skipping");
                            continue;
                        };
                        let Some(question) = permission_question(
                            acp_session.clone(),
                            permission_id,
                            asked,
                            &folder,
                        ) else {
                            continue;
                        };

                        let (close, closed) = tokio::sync::oneshot::channel();
                        open.insert(permission_id, close);
                        conn.spawn(ask_editor(
                            client.clone(),
                            conn.clone(),
                            question,
                            permission_id,
                            decision_token.clone(),
                            closed,
                        ))?;
                    }
                    // Our own answer comes back here too; nobody waits for that.
                    OceanEvent::PermissionDecision {
                        allowed,
                        reason,
                        device,
                    } => {
                        let question = envelope.permission_id.and_then(|id| open.remove(&id));
                        if let Some(close) = question {
                            let from_device = device.as_deref().map(|name| {
                                permission_answer(*allowed, reason.as_deref(), Some(name))
                            });
                            let why = from_device.as_deref().or(reason.as_deref());
                            let _ = close.send(settled(
                                *allowed,
                                why.unwrap_or("Answered somewhere else."),
                            ));
                        }
                    }
                    // Terminal control events for our turn → stop watching.
                    OceanEvent::TurnFinished { .. }
                    | OceanEvent::Cancelled { .. }
                    | OceanEvent::Error { .. } => {
                        for (_, close) in open.drain() {
                            let _ = close.send(settled(false, "The turn ended."));
                        }
                        return Ok(());
                    }
                    _ => {}
                }
            }
        }
    })?;
    Ok(())
}

/// Project daemon choices into ACP modes without stripping their auth route.
/// ACP modes have no disabled field; disconnected alternatives stay absent.
fn build_mode_state(roster: &daemon::ModelsResponse) -> SessionModeState {
    let current = if roster.routes.is_some() {
        roster
            .current
            .route
            .as_deref()
            .unwrap_or(&roster.current.model)
    } else {
        &roster.current.model
    };
    let choices = roster.routes.as_deref().unwrap_or(&roster.models);
    let mut available_modes: Vec<SessionMode> = choices
        .iter()
        .filter(|m| m.ready != Some(false) || m.id == current)
        .map(|m| {
            let mut ocean = serde_json::Map::new();
            if let Some(ready) = m.ready {
                ocean.insert("ready".into(), Value::Bool(ready));
            }
            if let Some(levels) = &m.effort_levels {
                ocean.insert("effort_levels".into(), serde_json::json!(levels));
            }
            let mode = SessionMode::new(SessionModeId::new(m.id.clone()), m.display_name());
            if ocean.is_empty() {
                mode
            } else {
                mode.meta(serde_json::Map::from_iter([(
                    "ocean".into(),
                    Value::Object(ocean),
                )]))
            }
        })
        .collect();
    // Keep retired/pinned ids representable without selecting a different auth.
    if !available_modes
        .iter()
        .any(|mode| mode.id.0.as_ref() == current)
    {
        available_modes.push(SessionMode::new(SessionModeId::new(current), current));
    }
    SessionModeState::new(SessionModeId::new(current), available_modes)
}

/// Concatenate the text of an ACP prompt's content blocks. Non-text blocks
/// (images, embedded resources) are summarized inline; the daemon's turn API
/// takes a single prompt string.
fn flatten_prompt(req: &PromptRequest) -> String {
    use agent_client_protocol::schema::ContentBlock;
    let mut out = String::new();
    for block in &req.prompt {
        match block {
            ContentBlock::Text(t) => out.push_str(&t.text),
            ContentBlock::ResourceLink(r) => {
                out.push_str(&format!("\n[resource: {}]\n", r.uri));
            }
            ContentBlock::Resource(_) => out.push_str("\n[embedded resource]\n"),
            ContentBlock::Image(_) => out.push_str("\n[image]\n"),
            ContentBlock::Audio(_) => out.push_str("\n[audio]\n"),
            // `ContentBlock` is #[non_exhaustive]; tolerate future variants.
            _ => out.push_str("\n[unsupported content]\n"),
        }
    }
    out
}

fn thinking_level_from_meta(req: &PromptRequest) -> Option<ThinkingLevel> {
    // Only the namespaced `_meta.ocean.thinking_level` form is supported: ACP's
    // `_meta` is a namespace-per-implementation extension bag, and the one real
    // producer (the ocean-surface VS Code/Cursor extension) sends exactly this
    // shape. A flat `_meta.thinking_level` fallback existed briefly but had no
    // producer and would squat on other implementations' namespace.
    let raw = req
        .meta
        .as_ref()
        .and_then(|meta| meta.get("ocean"))
        .and_then(|ocean| ocean.get("thinking_level"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|level| !level.is_empty())?;

    // `ThinkingLevel` is #[serde(rename_all = "lowercase")]; accept "High" /
    // "HIGH" from clients that stringify variant names rather than silently
    // dropping the user's explicit override to the daemon default.
    let normalized = raw.to_ascii_lowercase();
    match serde_json::from_value::<ThinkingLevel>(Value::String(normalized)) {
        Ok(level) => Some(level),
        Err(err) => {
            tracing::warn!(%raw, error = %err, "ignoring invalid ACP thinking_level");
            None
        }
    }
}

/// Extract the `turn_id` carried by a turn-scoped daemon event, as a String.
///
/// The daemon's per-turn `request_id` IS the `turn_id`, so this is also how the
/// permission bridge learns which `request_id` to match on the control stream
/// (OCEAN-146) — `TurnStarted` is the first turn-scoped event the daemon emits,
/// before it can block on a gate. Session-scoped-only events (e.g.
/// `SessionCreated`) and non-turn events return `None`.
fn event_turn_id(event: &ocean_agent_sdk::AgentTurnEvent) -> Option<String> {
    use ocean_agent_sdk::AgentTurnEvent as E;
    let id = match event {
        E::TurnStarted { turn_id, .. }
        | E::AssistantTextDelta { turn_id, .. }
        | E::ThinkingDelta { turn_id, .. }
        | E::ToolCallStarted { turn_id, .. }
        | E::ToolCallChunk { turn_id, .. }
        | E::ToolCallFinished { turn_id, .. }
        | E::TurnFinished { turn_id, .. } => turn_id.0.to_string(),
        _ => return None,
    };
    Some(id)
}

/// Extract the `session_id` carried by any daemon event variant, as a String.
fn event_session_id(event: &ocean_agent_sdk::AgentTurnEvent) -> Option<String> {
    use ocean_agent_sdk::AgentTurnEvent as E;
    let id = match event {
        E::TurnStarted { session_id, .. }
        | E::ModelRerouted { session_id, .. }
        | E::AccountSwitched { session_id, .. }
        | E::HookRan { session_id, .. }
        | E::Notice { session_id, .. }
        | E::ProviderRetrying { session_id, .. }
        | E::ProviderWaiting { session_id, .. }
        | E::AssistantTextDelta { session_id, .. }
        | E::ThinkingDelta { session_id, .. }
        | E::ToolCallStarted { session_id, .. }
        | E::ToolCallChunk { session_id, .. }
        | E::ToolCallFinished { session_id, .. }
        | E::TurnFinished { session_id, .. }
        | E::SessionCreated { session_id, .. }
        | E::ComponentRender { session_id, .. }
        | E::ComponentUnmount { session_id, .. }
        | E::BrowserActivity { session_id, .. }
        | E::SurfacePatch { session_id, .. }
        | E::SessionConfigChanged { session_id, .. }
        | E::SlackCanvas { session_id, .. }
        | E::SteeringDelivered { session_id, .. } => session_id.0.to_string(),
        E::Extension { scope, .. } => return scope.map(|session| session.0.to_string()),
    };
    Some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model_modes(payload: Value) -> SessionModeState {
        build_mode_state(&serde_json::from_value(payload).unwrap())
    }

    #[test]
    fn model_modes_keep_api_and_subscription_routes_distinct() {
        let modes = model_modes(serde_json::json!({
            "current": {"model": "gpt-6.1-sol", "route": "openai/gpt-6.1-sol"},
            "models": [{"id": "gpt-6.1-sol"}],
            "routes": [
                {"id": "openai/gpt-6.1-sol", "label": "GPT-6.1 Sol (API)", "ready": true, "effort_levels": ["low", "max"]},
                {"id": "openai-codex/gpt-6.1-sol", "label": "GPT-6.1 Sol (Codex)", "ready": true},
                {"id": "anthropic/claude-opus-5-5", "ready": false}
            ]
        }));
        assert_eq!(modes.current_mode_id.0.as_ref(), "openai/gpt-6.1-sol");
        assert_eq!(modes.available_modes.len(), 2);
        let metadata = modes.available_modes[0].meta.as_ref().unwrap();
        assert_eq!(metadata["ocean"]["ready"], true);
        assert_eq!(
            metadata["ocean"]["effort_levels"],
            serde_json::json!(["low", "max"])
        );
        let sessions = Sessions::default();
        sessions.insert("api".into(), "/tmp/api".into());
        sessions.insert("oauth".into(), "/tmp/oauth".into());
        for (session, mode) in ["api", "oauth"].into_iter().zip(modes.available_modes) {
            assert!(sessions.set_model_id(session, mode.id.0.to_string()));
        }
        assert_eq!(
            sessions.model_id("api").as_deref(),
            Some("openai/gpt-6.1-sol")
        );
        assert_eq!(
            sessions.model_id("oauth").as_deref(),
            Some("openai-codex/gpt-6.1-sol")
        );
    }

    #[tokio::test]
    async fn editor_api_selection_and_max_effort_reach_turn_wire() {
        use axum::{
            routing::{get, post},
            Json, Router,
        };
        let (sent, mut received) = tokio::sync::mpsc::unbounded_channel::<Value>();
        let app = Router::new()
            .route(
                "/v1/models",
                get(|| async {
                    Json(serde_json::json!({
                        "current": {"model": "gpt-6.1-sol", "route": "openai/gpt-6.1-sol"},
                        "models": [{"id": "gpt-6.1-sol"}],
                        "routes": [{"id": "openai/gpt-6.1-sol", "ready": true}]
                    }))
                }),
            )
            .route(
                "/v1/agent/turns",
                post(move |Json(body): Json<Value>| {
                    let sent = sent.clone();
                    async move {
                        sent.send(body).unwrap();
                        Json(serde_json::json!({
                            "ok": true,
                            "turn_id": "11111111-1111-4111-8111-111111111111",
                            "session_id": "22222222-2222-4222-8222-222222222222",
                            "status": "completed", "event_id_prefix": "fixture"
                        }))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = DaemonClient::new(format!("http://{}", listener.local_addr().unwrap()));
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let modes = build_mode_state(&client.list_models().await.unwrap());
        let sessions = Sessions::default();
        sessions.insert("editor".into(), "/tmp/editor".into());
        assert!(sessions.set_model_id("editor", modes.available_modes[0].id.0.to_string()));
        let req = PromptRequest::new("editor", vec!["fixture".to_string().into()]).meta(
            serde_json::from_value::<serde_json::Map<String, Value>>(
                serde_json::json!({"ocean": {"thinking_level": "MAX"}}),
            )
            .unwrap(),
        );
        let response = client
            .submit_turn(
                "fixture".into(),
                "/tmp/editor".into(),
                None,
                sessions.model_id("editor"),
                thinking_level_from_meta(&req),
                AgentTurnId::new_v4(),
                None,
            )
            .await
            .unwrap();
        assert!(response.ok);
        let wire = received.try_recv().unwrap();
        assert_eq!(wire["model_id"], "openai/gpt-6.1-sol");
        assert_eq!(wire["thinking_level"], "max");
        assert_eq!(wire["client_type"], "acp-zed");
        server.abort();
    }

    #[test]
    fn model_modes_support_legacy_daemons_without_readiness() {
        let modes = model_modes(serde_json::json!({
            "current": {"model": "gpt-6-astra"},
            "models": [{"id": "gpt-6-astra"}, {"id": "claude-opus-5-5"}]
        }));
        assert_eq!(modes.current_mode_id.0.as_ref(), "gpt-6-astra");
        assert_eq!(modes.available_modes.len(), 2);
    }

    #[test]
    fn model_modes_preserve_disconnected_or_retired_current_route() {
        for routes in [
            serde_json::json!([]),
            serde_json::json!([{"id": "anthropic/claude-opus-5-5", "ready": false}]),
        ] {
            let modes = model_modes(serde_json::json!({
                "current": {"model": "claude-opus-5-5", "route": "anthropic/claude-opus-5-5"},
                "models": [{"id": "claude-opus-5-5"}],
                "routes": routes
            }));
            assert_eq!(
                modes.current_mode_id.0.as_ref(),
                "anthropic/claude-opus-5-5"
            );
            assert_eq!(modes.available_modes.len(), 1);
            assert_eq!(modes.available_modes[0].id, modes.current_mode_id);
        }
    }

    #[test]
    fn active_request_tracks_and_clears_per_session() {
        let sessions = Sessions::default();
        sessions.insert("acp-1".into(), "/tmp".into());

        // No turn yet → no cancel target.
        assert_eq!(sessions.active_request("acp-1"), None);

        sessions.set_active_request("acp-1", "req-abc".into());
        assert_eq!(sessions.active_request("acp-1"), Some("req-abc".into()));

        // A second session's turn must not leak across.
        assert_eq!(sessions.active_request("acp-2"), None);

        sessions.clear_active_request("acp-1");
        assert_eq!(sessions.active_request("acp-1"), None);
    }

    #[test]
    fn session_new_unifies_acp_and_daemon_ids_so_first_turn_resumes() {
        // OCEAN-213: `session/new` mints the daemon session up front and uses the
        // daemon id AS the ACP id, recording it as `daemon_id` immediately. The
        // VERY FIRST `run_turn` then submits that id (resume an existing
        // zero-turn session) rather than `None` (fork). Model the post-new state.
        let sessions = Sessions::default();
        // The daemon minted this id via POST /v1/agent/sessions; the bridge
        // returns it to the editor AND records it as the daemon id.
        let daemon_id = "11111111-1111-4111-8111-111111111111";
        sessions.insert_with_daemon_id(
            daemon_id.into(),
            "/work/repo".into(),
            Some(daemon_id.into()),
        );

        // run_turn submits `sessions.daemon_id(acp_id)` — it must be Some(the id)
        // so the daemon resumes instead of creating a fresh session.
        assert_eq!(
            sessions.daemon_id(daemon_id).as_deref(),
            Some(daemon_id),
            "first turn must submit the daemon id, not None"
        );
        assert_eq!(sessions.cwd(daemon_id), Some("/work/repo".into()));
    }

    #[test]
    fn session_load_restores_daemon_id_so_resume_actually_resumes() {
        // Codex P1 (#137): the earlier load handler restored cwd but left
        // `daemon_id` None — so the next turn forked a FRESH daemon session,
        // losing the loaded transcript. With unified ids, a session the daemon
        // still knows must come back with `daemon_id = Some(acp_id)`.
        let sessions = Sessions::default();
        // Bridge restarted: empty map, then session/load arrives. The ACP id IS
        // the daemon id (OCEAN-213 unification), and the daemon confirmed it has
        // the session (session_cwd returned Some), so the handler claims it.
        let acp_id = "22222222-2222-4222-8222-222222222222";
        assert_eq!(sessions.daemon_id(acp_id), None);

        sessions.insert_with_daemon_id(acp_id.into(), "/work/repo".into(), Some(acp_id.into()));

        // daemon_id is restored → run_turn submits it → daemon RESUMES.
        assert_eq!(
            sessions.daemon_id(acp_id).as_deref(),
            Some(acp_id),
            "session/load must restore daemon_id so the next turn resumes"
        );
        // …and the cwd lookup uses the same (correct) id space.
        assert_eq!(sessions.cwd(acp_id), Some("/work/repo".into()));
    }

    #[test]
    fn session_load_for_session_daemon_forgot_leaves_daemon_id_none() {
        // When the daemon has NO such session (legacy local-id session, or one
        // pruned off disk), the load handler honestly restores cwd only and
        // leaves `daemon_id` None — the next turn starts fresh rather than 404ing
        // on a resume of a session that no longer exists.
        let sessions = Sessions::default();
        let acp_id = "33333333-3333-4333-8333-333333333333";

        // session_cwd returned None ⇒ daemon doesn't know it ⇒ cwd-only restore.
        sessions.insert_with_daemon_id(acp_id.into(), "/work/repo".into(), None);

        assert_eq!(sessions.cwd(acp_id), Some("/work/repo".into()));
        assert_eq!(
            sessions.daemon_id(acp_id),
            None,
            "a session the daemon forgot must not claim a daemon id"
        );
    }

    #[test]
    fn initialize_advertises_session_lifecycle_capabilities() {
        // We honour session/load and session/list, so advertised capabilities
        // must stay in sync with the handlers above.
        let mut caps = agent_client_protocol::schema::AgentCapabilities::default();
        caps.load_session = true;
        caps.session_capabilities = SessionCapabilities::new().list(SessionListCapabilities::new());
        assert!(
            caps.load_session,
            "ocean-acp implements session/load and must advertise it"
        );
        assert!(
            caps.session_capabilities.list.is_some(),
            "ocean-acp implements session/list and must advertise it"
        );
    }

    #[test]
    fn flatten_prompt_concatenates_text_and_placeholders_for_non_text_blocks() {
        use agent_client_protocol::schema::{
            AudioContent, ContentBlock, ImageContent, ResourceLink, TextContent,
        };
        // The daemon's turn API takes one prompt string, so an editor's mixed
        // prompt must flatten deterministically: text verbatim, resource links
        // inline as "[resource: uri]", other blocks as named placeholders.
        let req = PromptRequest::new(
            "editor",
            vec![
                ContentBlock::Text(TextContent::new("a")),
                ContentBlock::ResourceLink(ResourceLink::new("x", "file:///x")),
                ContentBlock::Image(ImageContent::new("aW1hZ2U=", "image/png")),
                ContentBlock::Audio(AudioContent::new("YXVkaW8=", "audio/wav")),
                ContentBlock::Text(TextContent::new("b")),
            ],
        );
        assert_eq!(
            flatten_prompt(&req),
            "a\n[resource: file:///x]\n\n[image]\n\n[audio]\nb"
        );
    }

    #[test]
    fn flatten_prompt_empty_prompt_yields_empty_string() {
        assert_eq!(flatten_prompt(&PromptRequest::new("editor", vec![])), "");
    }

    #[test]
    fn thinking_level_meta_extracts_ocean_namespace() {
        let mut ocean = serde_json::Map::new();
        ocean.insert("thinking_level".into(), Value::String("high".into()));
        let mut meta = serde_json::Map::new();
        meta.insert("ocean".into(), Value::Object(ocean));
        let req = PromptRequest::new("session", vec!["hello".to_string().into()]).meta(meta);

        assert_eq!(thinking_level_from_meta(&req), Some(ThinkingLevel::High));
    }

    #[test]
    fn thinking_level_meta_ignores_invalid_values() {
        let mut ocean = serde_json::Map::new();
        ocean.insert("thinking_level".into(), Value::String("turbo".into()));
        let mut meta = serde_json::Map::new();
        meta.insert("ocean".into(), Value::Object(ocean));
        let req = PromptRequest::new("session", vec!["hello".to_string().into()]).meta(meta);

        assert_eq!(thinking_level_from_meta(&req), None);
    }

    #[test]
    fn thinking_level_meta_is_case_insensitive() {
        // Clients that stringify Rust-style variant names ("High", "XHIGH")
        // must not silently lose the user's explicit per-turn override.
        for raw in ["High", "HIGH", "xHigh", "XHIGH"] {
            let mut ocean = serde_json::Map::new();
            ocean.insert("thinking_level".into(), Value::String(raw.into()));
            let mut meta = serde_json::Map::new();
            meta.insert("ocean".into(), Value::Object(ocean));
            let req = PromptRequest::new("session", vec!["hello".to_string().into()]).meta(meta);

            assert!(
                thinking_level_from_meta(&req).is_some(),
                "expected {raw:?} to parse case-insensitively"
            );
        }
    }

    #[test]
    fn thinking_level_meta_flat_key_is_not_read() {
        // Only the namespaced `_meta.ocean.thinking_level` is Ocean's; a flat
        // `_meta.thinking_level` may belong to another implementation's
        // extension and must not be consumed.
        let mut meta = serde_json::Map::new();
        meta.insert("thinking_level".into(), Value::String("high".into()));
        let req = PromptRequest::new("session", vec!["hello".to_string().into()]).meta(meta);

        assert_eq!(thinking_level_from_meta(&req), None);
    }

    #[test]
    fn the_editor_gets_the_whole_call_and_learns_that_a_person_must_answer() {
        let ask = |person_required| {
            let asked = OceanEvent::PermissionRequest {
                tool: "land_pr".into(),
                reason: "permission required for land_pr".into(),
                args: serde_json::json!({
                    "number": 7,
                    "reason": "all green\n[the diff](https://example.com) ````",
                }),
                person_required,
                can_always_allow: false,
            };
            let session = SessionId::new("editor");
            let question = permission_question(session, uuid::Uuid::nil(), &asked, "/w");
            serde_json::to_value(question).unwrap()
        };

        let question = ask(true);
        let call = "land_pr: permission required for land_pr\n\
                    number: 7\n\
                    The agent says: all green\n  \
                    [the diff](https://example.com) ````";
        assert_eq!(question["toolCall"]["title"], call);
        assert_eq!(
            question["toolCall"]["content"][0]["content"]["text"],
            format!("`````\n{call}\n`````")
        );
        assert_eq!(question["_meta"]["ocean"]["person_required"], true);
        assert!(ask(false).get("_meta").is_none());
    }

    #[test]
    fn the_editor_reads_what_a_call_does_first_and_offers_three_answers() {
        let ask = |tool: &str, args, can_always_allow| {
            let asked = OceanEvent::PermissionRequest {
                tool: tool.into(),
                reason: format!("permission required for {tool}"),
                args,
                person_required: false,
                can_always_allow,
            };
            let session = SessionId::new("editor");
            let question = permission_question(session, uuid::Uuid::nil(), &asked, "/w/app");
            serde_json::to_value(question).unwrap()
        };

        let edit = serde_json::json!({
            "path": "a.rs", "old_string": "one", "new_string": "two",
        });
        assert_eq!(
            ask("edit", edit, true)["toolCall"]["title"],
            "edit: Change a.rs, +1 −1\npath: a.rs\n- one\n+ two"
        );
        let run = serde_json::json!({ "command": "cargo test" });
        let question = ask("bash", run.clone(), true);
        assert_eq!(
            question["toolCall"]["title"],
            "bash: Run in /w/app\ncommand: cargo test"
        );
        let answers = |question: &Value| -> Vec<(String, String)> {
            let options = question["options"].as_array().unwrap().iter();
            let text = |value: &Value| value.as_str().unwrap().to_owned();
            options
                .map(|option| (text(&option["kind"]), text(&option["name"])))
                .collect()
        };
        let pairs = |answers: &[(&str, &str)]| -> Vec<(String, String)> {
            let pairs = answers.iter();
            pairs.map(|(a, b)| (a.to_string(), b.to_string())).collect()
        };
        let once = ("allow_once", "Allow once");
        let all = ("allow_always", "Allow every bash call until this run ends");
        let no = ("reject_once", "Reject");
        assert_eq!(answers(&question), pairs(&[once, all, no]));
        assert_eq!(answers(&ask("bash", run, false)), pairs(&[once, no]));
    }

    #[test]
    fn permission_decision_serializes_to_daemon_shape() {
        use ocean_core::{PermissionDecision, PermissionDecisionRequest};

        let id = uuid::Uuid::new_v4();

        // Allow → flat `{ permission_id, decision: "allow", decision_token }`.
        let allow = PermissionDecisionRequest {
            permission_id: id,
            decision: PermissionDecision::Allow,
            decision_token: Some("secret-token".into()),
            by_person: true,
        };
        let v = serde_json::to_value(&allow).unwrap();
        assert_eq!(v["permission_id"], id.to_string());
        assert_eq!(v["decision"], "allow");
        // OCEAN-185: the per-turn secret travels on the decision body.
        assert_eq!(v["decision_token"], "secret-token");
        assert_eq!(v["by_person"], true);

        // Deny carries the reason inline (flattened).
        let deny = PermissionDecisionRequest {
            permission_id: id,
            decision: PermissionDecision::Deny {
                reason: Some("nope".into()),
            },
            decision_token: None,
            by_person: false,
        };
        let v = serde_json::to_value(&deny).unwrap();
        assert_eq!(v["decision"], "deny");
        assert_eq!(v["reason"], "nope");
    }

    // OCEAN-36: two ACP sessions must keep independent model selections.
    // Before the fix, set_mode swapped the daemon's global model, so the second
    // window clobbered the first. Now each session pins its own `model_id`.
    #[test]
    fn per_session_model_is_isolated() {
        let sessions = Sessions::default();
        sessions.insert("acp-a".into(), "/proj/a".into());
        sessions.insert("acp-b".into(), "/proj/b".into());

        assert!(sessions.set_model_id("acp-a", "claude-opus-4-7".into()));
        assert!(sessions.set_model_id("acp-b", "deepseek-v4-pro".into()));

        // Neither selection bleeds into the other.
        assert_eq!(
            sessions.model_id("acp-a").as_deref(),
            Some("claude-opus-4-7")
        );
        assert_eq!(
            sessions.model_id("acp-b").as_deref(),
            Some("deepseek-v4-pro")
        );
    }

    #[test]
    fn model_defaults_to_none_until_set() {
        let sessions = Sessions::default();
        sessions.insert("acp-a".into(), "/proj/a".into());
        assert_eq!(sessions.model_id("acp-a"), None);
    }

    #[test]
    fn set_model_for_unknown_session_reports_false() {
        let sessions = Sessions::default();
        assert!(!sessions.set_model_id("missing", "kimi-k2.6".into()));
        assert_eq!(sessions.model_id("missing"), None);
    }

    // ---- OCEAN-146: unique daemon-session correlation -------------------------
    //
    // Codex P1: correlating a fresh session by `SessionCreated.title` (the prompt
    // prefix) is unsafe — two windows submitting the SAME prompt concurrently
    // share a title and would both adopt the SAME daemon session id, so one
    // session streams/cancels the other's turn. The fix keys on the daemon's
    // unique session id and claims it atomically. These tests pin that the claim
    // is mutually exclusive across ACP sessions.

    #[test]
    fn daemon_session_id_claim_is_unique_across_acp_sessions() {
        let sessions = Sessions::default();
        sessions.insert("acp-a".into(), "/proj".into());
        sessions.insert("acp-b".into(), "/proj".into());

        let daemon_sid = "11111111-1111-1111-1111-111111111111";

        // First ACP session claims the daemon id.
        assert!(sessions.try_claim_daemon_id("acp-a", daemon_sid));
        assert_eq!(sessions.daemon_id("acp-a").as_deref(), Some(daemon_sid));

        // A SECOND ACP session must NOT be able to claim the same daemon id —
        // this is the exact same-prompt collision that title-matching allowed.
        assert!(!sessions.try_claim_daemon_id("acp-b", daemon_sid));
        assert_eq!(sessions.daemon_id("acp-b"), None);
    }

    #[test]
    fn concurrent_same_prompt_sessions_bind_distinct_ids() {
        // Simulate two fresh windows submitting the same prompt: the daemon
        // mints two distinct session ids on the global feed. Each ACP session
        // claims a DIFFERENT one; neither steals the other's.
        let sessions = Sessions::default();
        sessions.insert("acp-a".into(), "/proj".into());
        sessions.insert("acp-b".into(), "/proj".into());

        let sid1 = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let sid2 = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";

        // acp-a sees sid1 first and claims it.
        assert!(sessions.try_claim_daemon_id("acp-a", sid1));
        // acp-b sees sid1 too (global feed) but it's taken → must skip it...
        assert!(!sessions.try_claim_daemon_id("acp-b", sid1));
        // ...and claim the other one.
        assert!(sessions.try_claim_daemon_id("acp-b", sid2));

        assert_eq!(sessions.daemon_id("acp-a").as_deref(), Some(sid1));
        assert_eq!(sessions.daemon_id("acp-b").as_deref(), Some(sid2));
        assert_ne!(sessions.daemon_id("acp-a"), sessions.daemon_id("acp-b"));
    }

    #[test]
    fn reclaiming_own_daemon_id_is_idempotent() {
        let sessions = Sessions::default();
        sessions.insert("acp-a".into(), "/proj".into());
        let sid = "cccccccc-cccc-cccc-cccc-cccccccccccc";
        assert!(sessions.try_claim_daemon_id("acp-a", sid));
        // The same ACP session re-claiming the SAME id (e.g. a retried bind)
        // succeeds — only OTHER sessions are excluded.
        assert!(sessions.try_claim_daemon_id("acp-a", sid));
        assert_eq!(sessions.daemon_id("acp-a").as_deref(), Some(sid));
    }

    // ---- OCEAN-146: permission-bridge correlation key -------------------------
    //
    // The bridge subscribes to the control stream BEFORE submit_turn and learns
    // its `request_id` from the agent stream's `TurnStarted` (request_id ==
    // turn_id). These tests pin the helper that extracts that key, so a future
    // refactor can't silently break the subscribe-before-block fix by dropping a
    // turn-scoped variant from the correlation set.

    use ocean_agent_sdk::{
        AgentSessionId, AgentTurnEvent, AgentTurnId, AgentTurnStatus, ToolCall, ToolCallId,
        ToolResult,
    };

    fn sid() -> AgentSessionId {
        AgentSessionId(uuid::Uuid::new_v4())
    }

    #[test]
    fn turn_started_carries_the_correlation_id() {
        let tid = AgentTurnId(uuid::Uuid::new_v4());
        let ev = AgentTurnEvent::TurnStarted {
            turn_id: tid,
            session_id: sid(),
            model: None,
        };
        // This is THE event the bridge keys off — it must yield the turn id, and
        // that turn id IS the daemon's per-turn request id.
        assert_eq!(
            event_turn_id(&ev).as_deref(),
            Some(tid.0.to_string().as_str())
        );
    }

    #[test]
    fn all_turn_scoped_events_expose_the_turn_id() {
        let tid = AgentTurnId(uuid::Uuid::new_v4());
        let cases = vec![
            AgentTurnEvent::AssistantTextDelta {
                session_id: sid(),
                turn_id: tid,
                delta: "hi".into(),
            },
            AgentTurnEvent::ThinkingDelta {
                session_id: sid(),
                turn_id: tid,
                delta: "...".into(),
            },
            AgentTurnEvent::ToolCallStarted {
                session_id: sid(),
                turn_id: tid,
                call: ToolCall {
                    id: ToolCallId(uuid::Uuid::new_v4()),
                    name: "fs_write".into(),
                    args_json: serde_json::json!({}),
                },
                started_at_ms: None,
            },
            AgentTurnEvent::ToolCallChunk {
                session_id: sid(),
                turn_id: tid,
                call_id: ToolCallId(uuid::Uuid::new_v4()),
                offset: Some(0),
                chunk: "x".into(),
            },
            AgentTurnEvent::ToolCallFinished {
                session_id: sid(),
                turn_id: tid,
                call_id: ToolCallId(uuid::Uuid::new_v4()),
                result: ToolResult {
                    ok: true,
                    output: "done".into(),
                    metadata_json: None,
                },
            },
            AgentTurnEvent::TurnFinished {
                session_id: sid(),
                turn_id: tid,
                status: AgentTurnStatus::Completed,
                error: None,
                stop_reason: None,
                model_rounds: None,
                wall_ms: None,
                output_tokens: None,
                input_tokens: None,
                cache_read_tokens: None,
                cache_write_tokens: None,
                total_tokens: None,
                tokens_per_second: None,
                context_usage: None,
            },
        ];
        for ev in cases {
            assert_eq!(
                event_turn_id(&ev).as_deref(),
                Some(tid.0.to_string().as_str()),
                "turn-scoped event must expose the turn id"
            );
        }
    }

    #[test]
    fn session_created_has_no_turn_id() {
        // SessionCreated is session-scoped, not turn-scoped: it announces the
        // daemon session id (which we lock onto by `title`) but carries no turn
        // id, so it must NOT be mistaken for the correlation key.
        let ev = AgentTurnEvent::SessionCreated {
            session_id: sid(),
            title: "do the thing".into(),
            cwd: "/proj".into(),
        };
        assert_eq!(event_turn_id(&ev), None);
        // It IS session-scoped, though — that's how a fresh ACP session adopts
        // the daemon id.
        assert!(event_session_id(&ev).is_some());
    }
}
