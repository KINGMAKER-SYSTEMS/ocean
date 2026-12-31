//! Thin async client for the Ocean daemon's agent HTTP+SSE API.
//!
//! The daemon owns all agent logic and sessions. This client does two things:
//!   1. `submit_turn` — POST a prompt to `/v1/agent/turns`.
//!   2. `event_stream` — subscribe to the daemon's `/v1/agent/events` SSE feed and
//!      yield decoded [`AgentTurnEvent`]s, of one session if its id is known.

use anyhow::{Context, Result};
use futures::{Stream, StreamExt};
use ocean_agent_sdk::{
    AgentSessionCreateRequest, AgentSessionCreateResponse, AgentSessionsResponse, AgentTurnEvent,
    AgentTurnId, AgentTurnRequest, AgentTurnResponse, ThinkingLevel,
};
use ocean_core::{EventEnvelope, PermissionDecision, PermissionDecisionRequest};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;
use std::pin::Pin;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio_util::io::StreamReader;

/// Default daemon bind address (matches `OCEAN_BIND` default in the daemon).
pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:4780";

/// Client surface tag reported to the daemon so it can tailor responses.
const CLIENT_TYPE: &str = "acp-zed";

/// A boxed byte stream that yields `io::Result<Bytes>`, suitable for `StreamReader`.
type IoByteStream = Pin<Box<dyn Stream<Item = std::io::Result<bytes::Bytes>> + Send>>;

#[derive(Clone)]
pub struct DaemonClient {
    base_url: String,
    http: reqwest::Client,
    /// Follows no proxy and no redirect, for what carries the owner's key.
    direct: reqwest::Client,
}

impl DaemonClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            // No global timeout: the SSE stream is long-lived. Per-request
            // timeouts could be applied on the unary calls if needed.
            http: reqwest::Client::new(),
            direct: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("an HTTP client"),
        }
    }

    /// A POST of what the person in the editor asks for. The owner's key proves that
    /// to an Ocean on this computer, which then does not let it wait behind the jobs
    /// of programs.
    async fn post_for_person(&self, url: &str) -> reqwest::RequestBuilder {
        let to = url.to_owned();
        let key = tokio::task::spawn_blocking(move || {
            // A test must not find the key of whoever runs it.
            let config = ocean_providers::default_config_dir().filter(|_| !cfg!(test))?;
            let file = config.join(ocean_providers::OPERATOR_KEY_FILE);
            ocean_providers::operator_key_for(&to, &file)
        });
        match key.await {
            Ok(Some(key)) => self.direct.post(url).header("x-ocean-operator", key),
            _ => self.http.post(url),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.http.get(format!("{}{path}", self.base_url))
    }

    pub fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.http.post(format!("{}{path}", self.base_url))
    }

    /// Fetch the daemon's model roster + currently selected model.
    /// Mirrors `GET /v1/models` — the same endpoint the TUI/surfaces read.
    pub async fn list_models(&self) -> Result<ModelsResponse> {
        let url = format!("{}/v1/models", self.base_url);
        self.http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("GET {url}"))?
            .error_for_status()
            .context("daemon rejected models list")?
            .json::<ModelsResponse>()
            .await
            .context("decode models response")
    }

    /// Swap the daemon's active *global* model. Mirrors `POST /v1/model
    /// { model }` and returns the now-current `(provider, model)` on success.
    ///
    /// OCEAN-36: ocean-acp no longer calls this on `session/set_mode` — that
    /// global swap raced two editor windows against each other. Model selection
    /// now rides per-turn via `AgentTurnRequest::model_id`. This method is kept
    /// as a thin client for the still-supported global endpoint (e.g. an
    /// operator CLI), hence `allow(dead_code)`.
    #[allow(dead_code)]
    pub async fn set_model(&self, model: &str) -> Result<(String, String)> {
        let url = format!("{}/v1/model", self.base_url);
        let resp: ModelSetResponse = self
            .http
            .post(&url)
            .json(&serde_json::json!({ "model": model }))
            .send()
            .await
            .with_context(|| format!("POST {url}"))?
            .error_for_status()
            .context("daemon rejected model swap")?
            .json()
            .await
            .context("decode model-set response")?;

        if !resp.ok {
            anyhow::bail!(resp.error.unwrap_or_else(|| "model swap failed".into()));
        }
        Ok((
            resp.provider.unwrap_or_default(),
            resp.model.unwrap_or_else(|| model.to_string()),
        ))
    }

    /// Choose `model` for a chat that stays on its owner's own computers, so that it may
    /// leave them. Any other chat needs no choice, because each turn names its model.
    pub async fn choose_model(&self, session_id: &str, model: &str) -> Result<()> {
        let url = format!("{}/v1/agent/sessions/{session_id}/config", self.base_url);
        let chat = self.http.get(&url).send().await;
        let chat: Value = chat.context("read the chat's model")?.json().await?;
        // An older daemon does not have the field.
        if chat["local_only"] != true {
            return Ok(());
        }
        let mut tries = 0;
        loop {
            let request = self.http.patch(&url).json(&json!({ "model": model }));
            let answer = request.send().await.context("choose the chat's model")?;
            let status = answer.status();
            if status.is_success() {
                return Ok(());
            }
            // After its last turn a chat is free within a moment.
            tries += 1;
            if status == StatusCode::CONFLICT && tries < 8 {
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            let refusal: Value = answer.json().await.unwrap_or_default();
            let why = refusal["error"].as_str().unwrap_or("no reason given");
            anyhow::bail!("this chat keeps its model: {why}");
        }
    }

    /// Create (mint + persist) a daemon session up front, binding it to `cwd`.
    /// Mirrors `POST /v1/agent/sessions`. Returns the daemon's freshly-minted
    /// session id and the workspace-bound cwd.
    ///
    /// OCEAN-213: the ACP bridge calls this at `session/new` so the ACP session
    /// id IT returns to the editor IS the daemon's id. Unifying the two id
    /// spaces is what makes `session/load` actually resume after a bridge
    /// restart — the id the editor replays is the daemon id, so the cwd lookup
    /// hits the right key and the next turn resumes the persisted transcript
    /// instead of silently forking a fresh one. Without this, the bridge minted
    /// a *local* id the daemon never knew, and the daemon→ACP mapping (learned
    /// lazily, held only in memory) was lost on restart.
    pub async fn create_session(&self, cwd: &str) -> Result<AgentSessionCreateResponse> {
        let url = format!("{}/v1/agent/sessions", self.base_url);
        let body = AgentSessionCreateRequest {
            workspace_root: cwd.to_string(),
            project_id: None,
            model: None,
            client_type: Some(CLIENT_TYPE.to_string()),
        };
        let resp = self
            .http
            .post(&url)
            .json(&body)
            .send()
            .await
            .with_context(|| format!("POST {url}"))?
            .error_for_status()
            .context("daemon rejected session create")?
            .json::<AgentSessionCreateResponse>()
            .await
            .context("decode session-create response")?;
        // The daemon returns an empty cwd + new id on a failed bind (it never
        // 4xxs the create on a bad cwd). Treat an empty cwd as a failure so the
        // caller falls back to its local id instead of binding to nothing.
        anyhow::ensure!(
            !resp.cwd.trim().is_empty(),
            "daemon session create returned an empty cwd (bind failed)"
        );
        Ok(resp)
    }

    /// Fetch a session's recorded working directory from the daemon.
    /// Mirrors `GET /v1/agent/sessions/{id}`, whose `AgentSession.cwd` the
    /// daemon resolves from the bound workspace root (falling back to the
    /// recorded cwd). Used by `session/load` to repopulate the bridge's
    /// per-session cwd after a bridge restart, instead of guessing with
    /// `env::current_dir()`. Returns `Ok(None)` if the session is unknown or
    /// carries no cwd.
    pub async fn session_cwd(&self, session_id: &str) -> Result<Option<String>> {
        let url = format!("{}/v1/agent/sessions/{}", self.base_url, session_id);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .with_context(|| format!("GET {url}"))?;
        // A missing session is not an error here — the caller can fall back to
        // the cwd the editor supplied on the load request.
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let resp = resp
            .error_for_status()
            .context("daemon rejected session detail read")?
            .json::<AgentSessionResponse>()
            .await
            .context("decode session detail response")?;
        Ok(resp
            .session
            .map(|s| s.cwd)
            .filter(|cwd| !cwd.trim().is_empty()))
    }

    /// List daemon sessions, optionally scoped to the ACP request cwd.
    /// Mirrors `GET /v1/agent/sessions`, preserving daemon pagination.
    pub async fn list_sessions(
        &self,
        cwd: Option<&Path>,
        cursor: Option<&str>,
    ) -> Result<AgentSessionsResponse> {
        let mut url = reqwest::Url::parse(&format!("{}/v1/agent/sessions", self.base_url))
            .context("build sessions URL")?;
        {
            let mut query = url.query_pairs_mut();
            // Filter an empty/whitespace cwd the same way the cursor is
            // filtered below: a type-legal `Some(PathBuf::from(""))` from an
            // ACP client must mean "no filter", not `?cwd=` (which the daemon
            // would treat as a real — and never-matching — workspace filter).
            if let Some(cwd) = cwd
                .map(|c| c.to_string_lossy().into_owned())
                .filter(|value| !value.trim().is_empty())
            {
                query.append_pair("cwd", &cwd);
            }
            if let Some(cursor) = cursor.filter(|value| !value.trim().is_empty()) {
                query.append_pair("cursor", cursor);
            }
        }

        let resp = self
            .http
            .get(url.clone())
            .send()
            .await
            .with_context(|| format!("GET {url}"))?
            .error_for_status()
            .context("daemon rejected sessions list")?
            .json::<AgentSessionsResponse>()
            .await
            .context("decode sessions response")?;
        if !resp.ok {
            anyhow::bail!(
                "{}",
                resp.error
                    .unwrap_or_else(|| "daemon sessions list failed".to_string())
            );
        }
        Ok(resp)
    }

    /// Submit a turn. The daemon creates a session lazily when `session_id`
    /// is `None`; in that case the real id arrives via the SSE
    /// `session_created` / `turn_started` events and in the response body.
    ///
    /// `message_id` is the id of this prompt, and of its first turn. The
    /// daemon saves it and answers a repeat of the same request with that
    /// first turn instead of starting a second one, so the caller sends the
    /// same id again when a transport error loses the answer.
    #[allow(clippy::too_many_arguments)]
    pub async fn submit_turn(
        &self,
        prompt: String,
        cwd: String,
        session_id: Option<String>,
        model_id: Option<String>,
        thinking_level: Option<ThinkingLevel>,
        message_id: AgentTurnId,
        // OCEAN-185 (P0): per-turn permission secret minted by the bridge. The
        // daemon binds the gate to it and never broadcasts it; the bridge replays
        // it on each decision POST so the decision is bound to this submitter.
        decision_token: Option<String>,
    ) -> Result<AgentTurnResponse> {
        let body = AgentTurnRequest {
            project_command: None,
            session_id: session_id
                .as_deref()
                .map(parse_session_id)
                .transpose()?
                .map(ocean_agent_sdk::AgentSessionId),
            prompt,
            cwd,
            guidance: None,
            project_id: None,
            client_type: Some(CLIENT_TYPE.to_string()),
            // Per-turn reasoning override from ACP metadata; None preserves the
            // daemon's global thinking_level.
            thinking_level,
            // Per-session model override (OCEAN-36): drives this turn only.
            model_id,
            // ACP bridge does not use named model-role indirection.
            role: None,
            // ACP bridge does not attach images to turns (yet).
            images: None,
            decision_token,
            // ACP bridge does not select a named folder-as-agent.
            agent: None,
            require_named_agent: false,
            exact_model: false,
            // ACP bridge is not an in-browser surface (OCEAN-40).
            client_context: None,
            max_turns: None,
            advisor: None,
            // The id of this prompt (#2791). A repeat sends the same one and
            // gets the first turn back.
            message_id: Some(message_id),
            ..Default::default()
        };

        let url = format!("{}/v1/agent/turns", self.base_url);
        let resp = self
            .post_for_person(&url)
            .await
            .json(&body)
            .send()
            .await
            .with_context(|| {
                format!(
                    "POST {url} (is the Ocean daemon running on {}?)",
                    self.base_url
                )
            })?;
        let status = resp.status();
        if !status.is_success() {
            let refusal: serde_json::Value = resp.json().await.unwrap_or_default();
            let reason = refusal["error"]
                .as_str()
                .map_or_else(|| status.to_string(), str::to_owned);
            anyhow::bail!("daemon rejected the turn: {reason}");
        }

        resp.json::<AgentTurnResponse>()
            .await
            .context("decode AgentTurnResponse")
    }

    /// Whether `err` from [`Self::submit_turn`] lost the exchange with the daemon (reset,
    /// timeout, no answer), so that the daemon may or may not have taken the prompt. A
    /// refusal with an answer from the daemon is not one.
    pub fn is_transport_error(err: &anyhow::Error) -> bool {
        err.chain()
            .filter_map(|cause| cause.downcast_ref::<reqwest::Error>())
            .any(|e| !e.is_status() && !e.is_decode() && !e.is_builder() && !e.is_redirect())
    }

    /// Open the daemon's agent event stream, for one daemon session or, before its
    /// id is known, for all of them; then filter by `session_id` downstream.
    ///
    /// The daemon mints the session at `session/new`, so the id is only missing when
    /// that failed. The daemon sends nothing about sessions to a subscriber that
    /// names none (OCEAN-15), so such a turn needs `?all=1` or it would never see
    /// its own `TurnFinished`. It gets no live output of running commands.
    pub async fn event_stream(&self, session_id: Option<&str>) -> Result<EventStream> {
        let scope = session_id.map_or("all=1".into(), |id| {
            format!("session_id={id}&live_output=1")
        });
        let url = format!("{}/v1/agent/events?{scope}", self.base_url);
        let resp = self
            .http
            .get(&url)
            .header("Accept", "text/event-stream")
            .send()
            .await
            .with_context(|| format!("GET {url} (SSE)"))?
            .error_for_status()
            .context("daemon rejected the event subscription")?;

        // reqwest byte stream -> io::Result -> AsyncRead -> line reader. SSE
        // frames are newline-delimited `field: value` lines; we only care
        // about `data:`.
        let byte_stream: IoByteStream = Box::pin(
            resp.bytes_stream()
                .map(|res| res.map_err(std::io::Error::other)),
        );
        let lines = BufReader::new(StreamReader::new(byte_stream)).lines();
        Ok(EventStream { lines })
    }

    /// Open the daemon's GLOBAL legacy control stream (`/v1/events`). Unlike
    /// `/v1/agent/events` (typed `AgentTurnEvent`s), this feed carries the
    /// permission lifecycle — `PermissionRequest` / `PermissionDecision` — that
    /// the agent stream omits. The bridge watches it during a turn so it can
    /// forward a pending tool approval to the editor. Yields decoded
    /// [`EventEnvelope`]s; filter by `request_id` / `session_id` downstream.
    pub async fn ocean_event_stream(&self) -> Result<OceanEventStream> {
        let url = format!("{}/v1/events", self.base_url);
        let resp = self
            .http
            .get(&url)
            .header("Accept", "text/event-stream")
            .send()
            .await
            .with_context(|| format!("GET {url} (SSE)"))?
            .error_for_status()
            .context("daemon rejected the control event subscription")?;

        let byte_stream: IoByteStream = Box::pin(
            resp.bytes_stream()
                .map(|res| res.map_err(std::io::Error::other)),
        );
        let lines = BufReader::new(StreamReader::new(byte_stream)).lines();
        Ok(OceanEventStream { lines })
    }

    /// Resolve a pending permission by id. Mirrors
    /// `POST /v1/permissions/{id}/decision`. This releases the daemon-side waiter
    /// the agent loop is blocked on. The bridge allows nothing by itself: a yes is
    /// the answer given in the editor, so it says that a person gave it.
    pub async fn decide_permission(
        &self,
        permission_id: uuid::Uuid,
        decision: PermissionDecision,
        // OCEAN-185: the per-turn secret minted at submit time. Replayed here so
        // the daemon can bind this decision to the turn's submitter; a missing or
        // wrong token is rejected 403.
        decision_token: Option<String>,
    ) -> Result<()> {
        let body = PermissionDecisionRequest {
            permission_id,
            by_person: !matches!(decision, PermissionDecision::Deny { .. }),
            decision,
            decision_token,
        };
        let url = format!(
            "{}/v1/permissions/{}/decision",
            self.base_url, permission_id
        );
        self.http
            .post(&url)
            .json(&body)
            .send()
            .await
            .with_context(|| format!("POST {url}"))?
            .error_for_status()
            .context("daemon rejected the permission decision")?;
        Ok(())
    }

    /// Cancel an in-flight request (a turn). Mirrors
    /// `POST /v1/requests/{id}/cancel`. The daemon's turn `request_id` IS the
    /// `turn_id` returned by `submit_turn`, so callers pass that through.
    pub async fn cancel_request(&self, request_id: uuid::Uuid) -> Result<()> {
        let url = format!("{}/v1/requests/{}/cancel", self.base_url, request_id);
        self.http
            .post(&url)
            .send()
            .await
            .with_context(|| format!("POST {url}"))?
            .error_for_status()
            .context("daemon rejected the cancel request")?;
        Ok(())
    }
}

/// A stream of decoded [`AgentTurnEvent`]s parsed from the daemon SSE feed.
///
/// The daemon frames each event as:
/// ```text
/// id: <uuid>
/// event: <type_name>
/// data: <json of AgentTurnEvent>
/// <blank line>
/// ```
/// The `data:` JSON is the fully self-describing tagged enum, so we ignore the
/// `event:` line and decode `data:` directly. Unparseable / unknown payloads
/// are skipped to stay forward-compatible.
pub struct EventStream {
    lines: Lines<BufReader<StreamReader<IoByteStream, bytes::Bytes>>>,
}

impl EventStream {
    /// Pull the next decoded event, or `Ok(None)` at end-of-stream.
    pub async fn next_event(&mut self) -> Result<Option<AgentTurnEvent>> {
        while let Some(line) = self.lines.next_line().await.context("read SSE line")? {
            let Some(rest) = line.strip_prefix("data:") else {
                continue;
            };
            let payload = rest.trim();
            if payload.is_empty() {
                continue;
            }
            match serde_json::from_str::<AgentTurnEvent>(payload) {
                Ok(ev) => return Ok(Some(ev)),
                // Daemon emits `{"type":"error",...}` control frames and may add
                // new event kinds; skip anything we can't decode — but log it
                // (OCEAN-101) so a new/unknown event variant isn't an invisible
                // drop that silently never reaches the editor.
                Err(e) => {
                    tracing::debug!(error = %e, payload, "skipping undecodable daemon AgentTurnEvent frame");
                    continue;
                }
            }
        }
        Ok(None)
    }
}

/// A stream of decoded [`EventEnvelope`]s parsed from the daemon's legacy
/// `/v1/events` SSE feed. Same line framing as [`EventStream`]; we decode the
/// `data:` payload as the flattened control envelope and skip anything that
/// isn't a recognisable envelope (e.g. `{"type":"error",…}` keep-alives).
pub struct OceanEventStream {
    lines: Lines<BufReader<StreamReader<IoByteStream, bytes::Bytes>>>,
}

impl OceanEventStream {
    /// Pull the next decoded control envelope, or `Ok(None)` at end-of-stream.
    pub async fn next_event(&mut self) -> Result<Option<EventEnvelope>> {
        while let Some(line) = self.lines.next_line().await.context("read SSE line")? {
            let Some(rest) = line.strip_prefix("data:") else {
                continue;
            };
            let payload = rest.trim();
            if payload.is_empty() {
                continue;
            }
            match serde_json::from_str::<EventEnvelope>(payload) {
                Ok(ev) => return Ok(Some(ev)),
                Err(e) => {
                    tracing::debug!(error = %e, payload, "skipping undecodable daemon EventEnvelope frame");
                    continue;
                }
            }
        }
        Ok(None)
    }
}

fn parse_session_id(s: &str) -> Result<uuid::Uuid> {
    uuid::Uuid::parse_str(s).with_context(|| format!("invalid session id: {s:?}"))
}

// --- session detail types (subset of the daemon's /v1/agent/sessions/{id}) --

/// Just the `cwd` we need off `GET /v1/agent/sessions/{id}`'s `session`
/// object. Deliberately a partial mirror: the real payload carries title,
/// timestamps, turns, etc., but the ACP bridge only needs the working dir to
/// repopulate a resumed session, so we decode the one field and let serde
/// ignore the rest.
#[derive(Debug, Clone, Deserialize)]
struct SessionDetailSlice {
    #[serde(default)]
    cwd: String,
}

/// Subset of `GET /v1/agent/sessions/{id}`'s response body.
#[derive(Debug, Clone, Deserialize)]
struct AgentSessionResponse {
    #[serde(default)]
    session: Option<SessionDetailSlice>,
}

// --- model roster types (mirror of the daemon's /v1/models payload) ---------

/// One selectable model, as the daemon reports it.
#[derive(Debug, Clone, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub ready: Option<bool>,
    #[serde(default)]
    pub effort_levels: Option<Vec<String>>,
}

impl ModelInfo {
    /// Human-facing name for the model picker: the daemon's label (else id),
    /// suffixed with the provider when it isn't already implied by the label.
    pub fn display_name(&self) -> String {
        let base = self.label.clone().unwrap_or_else(|| self.id.clone());
        match &self.provider {
            Some(p) if !base.to_lowercase().contains(&p.to_lowercase()) => format!("{base} · {p}"),
            _ => base,
        }
    }
}

/// The currently-selected model.
#[derive(Debug, Clone, Deserialize)]
pub struct CurrentModel {
    /// Provider backing the current model (kept for parity / future display).
    #[serde(default)]
    #[allow(dead_code)]
    pub provider: Option<String>,
    pub model: String,
    #[serde(default)]
    pub route: Option<String>,
}

/// Response body of `GET /v1/models`.
#[derive(Debug, Clone, Deserialize)]
pub struct ModelsResponse {
    pub current: CurrentModel,
    #[serde(default)]
    pub models: Vec<ModelInfo>,
    /// Qualified auth routes are authoritative when supplied by a newer daemon.
    #[serde(default)]
    pub routes: Option<Vec<ModelInfo>>,
}

/// Decoded body of `POST /v1/model`. Only used by [`DaemonClient::set_model`],
/// which OCEAN-36 left in place for the global endpoint but no longer calls on
/// the per-session path; hence `allow(dead_code)`.
#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize)]
struct ModelSetResponse {
    ok: bool,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        http::{Method, StatusCode, Uri},
        routing::any,
        Json, Router,
    };
    use serde_json::{json, Value};
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn submit_turn_sends_message_id_and_a_retry_sends_the_same_one() {
        let mut daemon = FakeDaemon::start(
            StatusCode::OK,
            json!({
                "ok": true,
                "turn_id": "11111111-1111-4111-8111-111111111111",
                "session_id": "22222222-2222-4222-8222-222222222222",
                "status": "completed",
                "event_id_prefix": "fixture"
            }),
        )
        .await;
        let message_id = AgentTurnId::new_v4();
        let prompt = || {
            (
                "fixture prompt".to_string(),
                "/workspace/editor".to_string(),
            )
        };
        let (first_prompt, cwd) = prompt();
        daemon
            .client
            .submit_turn(first_prompt, cwd, None, None, None, message_id, None)
            .await
            .unwrap();
        let (_, first) = daemon.request(Method::POST, "/v1/agent/turns");
        let first: Value = serde_json::from_slice(&first).unwrap();
        assert_eq!(first["message_id"], message_id.to_string());

        // The answer was lost on the way back (#2791): the same prompt goes
        // again under the same id, so the daemon answers with the first turn.
        let (again_prompt, cwd) = prompt();
        daemon
            .client
            .submit_turn(again_prompt, cwd, None, None, None, message_id, None)
            .await
            .unwrap();
        let (_, again) = daemon.request(Method::POST, "/v1/agent/turns");
        let again: Value = serde_json::from_slice(&again).unwrap();
        assert_eq!(again, first, "a retried prompt is the same request");
        assert_eq!(again["message_id"], message_id.to_string());
    }

    #[test]
    fn display_name_prefers_label_and_falls_back_to_id() {
        let labeled: ModelInfo =
            serde_json::from_value(json!({"id": "gpt-5", "label": "GPT-5"})).unwrap();
        let unlabeled: ModelInfo = serde_json::from_value(json!({"id": "gpt-5"})).unwrap();

        assert_eq!(labeled.display_name(), "GPT-5");
        assert_eq!(unlabeled.display_name(), "gpt-5");
    }

    #[test]
    fn display_name_appends_provider_unless_already_present_ignoring_case() {
        let labeled: ModelInfo = serde_json::from_value(json!({
            "id": "gpt-5", "label": "GPT-5", "provider": "openai"
        }))
        .unwrap();
        let embedded: ModelInfo = serde_json::from_value(json!({
            "id": "claude", "label": "Claude (Anthropic)", "provider": "anthropic"
        }))
        .unwrap();
        let unlabeled: ModelInfo =
            serde_json::from_value(json!({"id": "gpt-5", "provider": "openai"})).unwrap();

        assert_eq!(labeled.display_name(), "GPT-5 · openai");
        assert_eq!(embedded.display_name(), "Claude (Anthropic)");
        assert_eq!(unlabeled.display_name(), "gpt-5 · openai");
    }

    struct FakeDaemon {
        client: DaemonClient,
        requests: mpsc::UnboundedReceiver<(Method, Uri, bytes::Bytes)>,
        server: tokio::task::JoinHandle<()>,
    }

    impl FakeDaemon {
        async fn start(status: StatusCode, response: Value) -> Self {
            let (sent, requests) = mpsc::unbounded_channel();
            let app =
                Router::new().fallback(any(move |method: Method, uri: Uri, body: bytes::Bytes| {
                    let sent = sent.clone();
                    let response = response.clone();
                    async move {
                        sent.send((method, uri, body)).unwrap();
                        (status, Json(response))
                    }
                }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let client = DaemonClient::new(format!("http://{}/", listener.local_addr().unwrap()));
            let server = tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            Self {
                client,
                requests,
                server,
            }
        }

        fn request(&mut self, method: Method, path: &str) -> (Uri, bytes::Bytes) {
            let (actual_method, uri, body) = self.requests.try_recv().unwrap();
            assert_eq!(actual_method, method);
            assert_eq!(uri.path(), path);
            (uri, body)
        }
    }

    impl Drop for FakeDaemon {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    #[test]
    fn new_trims_trailing_slash() {
        let client = DaemonClient::new("http://127.0.0.1:4780/");
        assert_eq!(client.base_url(), "http://127.0.0.1:4780");
    }

    #[tokio::test]
    async fn list_sessions_omits_empty_query_values_and_encodes_set_values() {
        let mut daemon = FakeDaemon::start(
            StatusCode::OK,
            json!({"ok": true, "sessions": [], "next_cursor": "next-page", "has_more": true}),
        )
        .await;
        // Cross-product checks each empty filter independently, including when
        // the other filter is populated (not just when both are absent).
        for cwd in [None, Some(""), Some("  "), Some("/workspace/a & b")] {
            for cursor in [None, Some(""), Some("  "), Some("page+2/=?&")] {
                let response = daemon
                    .client
                    .list_sessions(cwd.map(Path::new), cursor)
                    .await
                    .unwrap();
                assert!(response.ok);
                assert!(response.sessions.is_empty());
                assert_eq!(response.next_cursor.as_deref(), Some("next-page"));
                assert!(response.has_more);
                let (uri, _) = daemon.request(Method::GET, "/v1/agent/sessions");
                let url = reqwest::Url::parse(&format!("http://fixture{uri}")).unwrap();
                let actual: Vec<_> = url.query_pairs().into_owned().collect();
                let mut expected = Vec::new();
                if let Some(cwd) = cwd.filter(|value| !value.trim().is_empty()) {
                    expected.push(("cwd".to_string(), cwd.to_string()));
                }
                if let Some(cursor) = cursor.filter(|value| !value.trim().is_empty()) {
                    expected.push(("cursor".to_string(), cursor.to_string()));
                }
                assert_eq!(actual, expected, "cwd={cwd:?}, cursor={cursor:?}");
            }
        }
    }

    #[tokio::test]
    async fn list_sessions_preserves_daemon_rejection_message() {
        let daemon = FakeDaemon::start(
            StatusCode::OK,
            json!({"ok": false, "error": "fixture sessions unavailable"}),
        )
        .await;
        let error = daemon.client.list_sessions(None, None).await.unwrap_err();
        assert_eq!(error.to_string(), "fixture sessions unavailable");
    }

    #[tokio::test]
    async fn create_session_posts_workspace_and_acp_client_type() {
        let session_id = "22222222-2222-4222-8222-222222222222";
        let mut daemon = FakeDaemon::start(
            StatusCode::OK,
            json!({"session_id": session_id, "cwd": "/workspace/editor", "client_type": "acp-zed"}),
        )
        .await;
        let response = daemon
            .client
            .create_session("/workspace/editor")
            .await
            .unwrap();
        assert_eq!(response.session_id.0.to_string(), session_id);
        assert_eq!(response.cwd, "/workspace/editor");
        let (_, body) = daemon.request(Method::POST, "/v1/agent/sessions");
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["workspace_root"], "/workspace/editor");
        assert_eq!(body["client_type"], "acp-zed");
    }

    #[tokio::test]
    async fn set_model_posts_model_and_decodes_selection() {
        let mut daemon = FakeDaemon::start(
            StatusCode::OK,
            json!({"ok": true, "provider": "fixture", "model": "selected-model"}),
        )
        .await;
        let selected = daemon
            .client
            .set_model("fixture/requested-model")
            .await
            .unwrap();
        assert_eq!(selected, ("fixture".into(), "selected-model".into()));
        let (_, body) = daemon.request(Method::POST, "/v1/model");
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"model": "fixture/requested-model"})
        );
    }

    #[tokio::test]
    async fn set_model_rejects_http_client_error() {
        let mut daemon = FakeDaemon::start(StatusCode::BAD_REQUEST, json!({"ok": false})).await;
        let error = daemon.client.set_model("unknown-model").await.unwrap_err();
        assert_eq!(error.to_string(), "daemon rejected model swap");
        assert_eq!(
            error.downcast_ref::<reqwest::Error>().unwrap().status(),
            Some(StatusCode::BAD_REQUEST)
        );
        daemon.request(Method::POST, "/v1/model");
    }

    #[tokio::test]
    async fn cancel_request_posts_to_request_specific_endpoint() {
        let mut daemon = FakeDaemon::start(StatusCode::OK, json!({"ok": true})).await;
        let request_id = uuid::Uuid::from_u128(42);
        daemon.client.cancel_request(request_id).await.unwrap();
        let (_, body) = daemon.request(Method::POST, &format!("/v1/requests/{request_id}/cancel"));
        assert!(body.is_empty());
    }

    #[tokio::test]
    async fn cancel_request_rejects_http_client_error() {
        let mut daemon = FakeDaemon::start(StatusCode::NOT_FOUND, json!({"ok": false})).await;
        let request_id = uuid::Uuid::from_u128(42);
        let error = daemon.client.cancel_request(request_id).await.unwrap_err();
        assert_eq!(error.to_string(), "daemon rejected the cancel request");
        assert_eq!(
            error.downcast_ref::<reqwest::Error>().unwrap().status(),
            Some(StatusCode::NOT_FOUND)
        );
        daemon.request(Method::POST, &format!("/v1/requests/{request_id}/cancel"));
    }

    #[tokio::test]
    async fn session_cwd_returns_cwd_from_session_detail() {
        let session_id = "33333333-3333-4333-8333-333333333333";
        let mut daemon =
            FakeDaemon::start(StatusCode::OK, json!({"session": {"cwd": "/work"}})).await;
        let cwd = daemon.client.session_cwd(session_id).await.unwrap();
        assert_eq!(cwd.as_deref(), Some("/work"));
        let (_, body) = daemon.request(Method::GET, &format!("/v1/agent/sessions/{session_id}"));
        assert!(body.is_empty());
    }

    #[tokio::test]
    async fn session_cwd_treats_not_found_as_none() {
        let session_id = "33333333-3333-4333-8333-333333333333";
        let mut daemon = FakeDaemon::start(StatusCode::NOT_FOUND, json!({"ok": false})).await;
        assert_eq!(daemon.client.session_cwd(session_id).await.unwrap(), None);
        daemon.request(Method::GET, &format!("/v1/agent/sessions/{session_id}"));
    }

    #[tokio::test]
    async fn session_cwd_filters_blank_cwd() {
        let daemon = FakeDaemon::start(StatusCode::OK, json!({"session": {"cwd": "  "}})).await;
        let cwd = daemon.client.session_cwd("any-session").await.unwrap();
        assert_eq!(cwd, None);
    }

    #[tokio::test]
    async fn session_cwd_returns_none_without_session() {
        let daemon = FakeDaemon::start(StatusCode::OK, json!({})).await;
        let cwd = daemon.client.session_cwd("any-session").await.unwrap();
        assert_eq!(cwd, None);
    }

    #[tokio::test]
    async fn session_cwd_rejects_server_error() {
        let mut daemon =
            FakeDaemon::start(StatusCode::INTERNAL_SERVER_ERROR, json!({"ok": false})).await;
        let error = daemon.client.session_cwd("any-session").await.unwrap_err();
        assert_eq!(error.to_string(), "daemon rejected session detail read");
        assert_eq!(
            error.downcast_ref::<reqwest::Error>().unwrap().status(),
            Some(StatusCode::INTERNAL_SERVER_ERROR)
        );
        daemon.request(Method::GET, "/v1/agent/sessions/any-session");
    }

    #[test]
    fn parse_session_id_accepts_uuid_and_rejects_garbage() {
        // ACP session ids ARE daemon UUIDs; a parse failure must say so in the
        // error message rather than surfacing uuid's bare "invalid character".
        let raw = "11111111-1111-4111-8111-111111111111";
        assert_eq!(
            parse_session_id(raw).unwrap(),
            uuid::Uuid::parse_str(raw).unwrap()
        );

        let error = parse_session_id("not-a-uuid").unwrap_err();
        assert!(
            error.to_string().contains("invalid session id"),
            "unexpected error: {error}"
        );
    }
}
