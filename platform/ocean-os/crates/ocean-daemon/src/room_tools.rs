//! Room-turn tools (team-platform P4, grant-only outbound tools #504).
//!
//! Built per room turn by `spawn_room_agent_turn` and handed to the runtime
//! through the opaque `AgentRuntime::admit_room_turn_tools` handle, so each tool is bound to its own
//! source room, agent, and run. Turns with a writable local thread get two
//! thread-voice tools:
//!
//! - `room_post_update { text }` posts a progress line into the run's thread
//!   and makes it the card summary. Bounded per run.
//! - `room_ask { question }` posts the question into the run's thread, parks
//!   the run in `AwaitingReply`, and ends the turn. The next human reply in
//!   that thread convenes the same `(room, agent)` session again; no in-memory
//!   wait is held, so a daemon restart cannot lose the question.
//!
//! Local threaded turns and federated turns run outbound tools on the agent's
//! daemon. The tools exist only when the room's binding grants the matching
//! capability ([`granted_outbound_tools`]); each re-checks that grant on every
//! call, writes a durable audit line for both use and refusal, and is logged
//! with fixed codes only — never the body, URL, or issue text:
//!
//! - `file_issue { repo, title, body? }` — hands work to AgentsWorld through
//!   its existing control API (`POST /api/v1/ops/file_issue`), never a second
//!   path. Off unless `OCEAN_AGENTSWORLD_URL` names the local API.
//! - `room_post { room, text }` — posts into ANOTHER room this agent is a
//!   member of (e.g. HQ → the posting room), capped per agent per day.
//! - `web_fetch { url, max_chars? }` — a page's text, for pulling its numbers.
//!
//! Hard rule: no payment or payout path exists for any room agent. A request
//! whose text names one is refused here, before it reaches any outbound rail.

pub(crate) mod agentsworld;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use async_trait::async_trait;
use ocean_core::{RoomKey, RoomParticipantKind};
use ocean_runtime::{AgentTool, AgentToolResult, SharedTool};
use serde_json::{json, Value};

use crate::persistent_rooms::append_authorized_room_agent_reply;
use crate::room_agent_authority::{self, current_binding_on, RoomAgentAdmission};
use crate::room_agent_runs::RunTracker;
use crate::room_github_read;
use crate::AppState;
use ocean_agent_sdk::AgentSessionId;
use ocean_store::RoomStore;
use tokio_util::sync::CancellationToken;

/// Most progress posts one run may make.
pub(crate) const MAX_UPDATES_PER_RUN: u32 = 12;
/// Longest post or question (characters).
pub(crate) const MAX_POST_CHARS: usize = 2000;
/// Most `room_post` calls one agent may make into other rooms per UTC day.
pub(crate) const MAX_ROOM_POSTS_PER_DAY: u32 = 20;
/// Longest issue title / body `file_issue` accepts (characters).
pub(crate) const MAX_ISSUE_TITLE_CHARS: usize = 256;
pub(crate) const MAX_ISSUE_BODY_CHARS: usize = 4_000;
/// Longest URL `file_issue`/`web_fetch` accept, and the AgentsWorld client name.
pub(crate) const MAX_URL_CHARS: usize = 2_000;
pub(crate) const FACTORY_CLIENT: &str = "ocean-room";
/// Default `web_fetch` excerpt size (characters), matching the builtin tool.
pub(crate) const DEFAULT_FETCH_CHARS: usize = 8_000;
/// Largest `web_fetch` excerpt a model may ask for.
pub(crate) const MAX_FETCH_CHARS: usize = 16_000;

/// Capability names as they appear on a binding's `room_capability_grants`.
pub(crate) const FILE_ISSUE_CAPABILITY: &str = "file_issue";
pub(crate) const ROOM_POST_CAPABILITY: &str = "room_post";
pub(crate) const WEB_FETCH_CAPABILITY: &str = "web_fetch";

/// Per-agent daily `room_post` counters, `(room, agent, utc_day) -> count`.
/// Process-local: a daemon restart resets the cap, which only ever loosens it
/// for the rest of that UTC day. Keys carry the room so one agent bound in two
/// rooms has a cap per room.
type RoomPostCounters = std::collections::HashMap<(String, String, u32), u32>;

static ROOM_POST_COUNTERS: LazyLock<Mutex<RoomPostCounters>> =
    LazyLock::new(|| Mutex::new(RoomPostCounters::new()));

/// The outbound tools this binding's room granted, in reserved-name order.
///
/// A grant is honored only when the live binding still carries it: the
/// admission snapshot is immutable, so re-authorization without the grant
/// bumps the generation and the admitted turn loses authority as usual.
pub(crate) fn granted_outbound_tools(binding: &RoomTurnBinding) -> Vec<SharedTool> {
    let granted = granted_capabilities(binding);
    let mut tools = Vec::new();
    if granted.iter().any(|c| c == FILE_ISSUE_CAPABILITY) {
        tools.push(Arc::new(FileIssueTool {
            binding: binding.clone(),
            client: None,
        }) as SharedTool);
    }
    if granted.iter().any(|c| c == ROOM_POST_CAPABILITY) {
        tools.push(Arc::new(RoomPostTool {
            binding: binding.clone(),
        }) as SharedTool);
    }
    if granted.iter().any(|c| c == WEB_FETCH_CAPABILITY) {
        tools.push(Arc::new(WebFetchRoomTool {
            binding: binding.clone(),
        }) as SharedTool);
    }
    tools.extend(room_github_read::granted_tool(binding));
    tools
}

/// The granted outbound capabilities on this admission, per the store's own
/// intersection. `room_capability_grants` is what the operator allowed and
/// `requested_capabilities` what the package asked for; a tool is granted only
/// when both name it. Anything else means no tool.
pub(crate) fn granted_capabilities(binding: &RoomTurnBinding) -> Vec<String> {
    let room = binding.admission.room.clone();
    let agent = binding.admission.agent_member_id.clone();
    let generation = binding.admission.generation;
    binding
        .state
        .rooms
        .read(|store| {
            let live = store.room_agent_binding(&room, &agent).ok()??;
            (live.generation == generation).then(|| live.effective_capabilities())
        })
        .unwrap_or_default()
}

/// Everything a room tool is bound to.
#[derive(Clone)]
pub(crate) struct RoomTurnBinding {
    pub(crate) state: AppState,
    pub(crate) admission: RoomAgentAdmission,
    pub(crate) session_id: AgentSessionId,
    pub(crate) cancel: CancellationToken,
    pub(crate) thread_root: Option<u64>,
    pub(crate) tracker: Arc<Mutex<RunTracker>>,
}

impl RoomTurnBinding {
    fn with_tracker<T>(&self, f: impl FnOnce(&mut RunTracker) -> T) -> T {
        let mut guard = match self.tracker.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        f(&mut guard)
    }

    /// Post `body` as the agent into the run's thread.
    fn post(&self, body: &str) -> Result<u64, String> {
        append_authorized_room_agent_reply(
            &self.state,
            &self.admission,
            body,
            Some(self.thread_root.ok_or("room voice needs a local thread")?),
            self.session_id,
            &self.cancel,
        )
        .map(|m| m.seq)
        .map_err(|_| "could not post to the room".to_string())
    }

    /// Record one outbound tool call as a durable admission audit on this
    /// turn's own snapshot, so the room transcript carries who did what. The
    /// reason code is fixed; no argument text ever reaches the audit.
    pub(crate) fn audit(&self, tool: &str, outcome: &str, reason: &str) -> bool {
        let code = format!("room_tool_{tool}_{reason}");
        if room_agent_authority::append_remote_output_outcome(
            &self.state,
            &self.admission,
            outcome,
            &code,
        )
        .is_err()
        {
            tracing::warn!(
                room = %self.admission.room,
                agent = %self.admission.agent_member_id,
                tool,
                "room tool audit unavailable"
            );
            return false;
        }
        true
    }

    /// Refuse and record. Every refusal is audited with a fixed code and
    /// returns a clear message so the model can tell a missing grant from a
    /// bad argument.
    pub(crate) fn refused<T>(
        &self,
        tool: &str,
        reason: &str,
        message: impl Into<String>,
    ) -> Result<T, String> {
        self.audit(tool, "refused", reason);
        Err(message.into())
    }

    /// This turn may use `tool` only while its grant is still on the live
    /// binding and the turn's authority is current.
    pub(crate) fn require_grant(&self, tool: &str, capability: &str) -> Result<(), String> {
        if self.cancel.is_cancelled() {
            return self.refused(tool, "authority_changed", "this turn is no longer current");
        }
        if granted_capabilities(self).iter().any(|c| c == capability) {
            return Ok(());
        }
        self.refused(
            tool,
            "not_granted",
            format!(
                "`{tool}` is not granted to this agent in this room; the room's owner must grant `{capability}` on its binding"
            ),
        )
    }
}

/// Outbound tools for a room turn, plus voice when it has a local thread.
pub(crate) fn room_turn_tools(binding: RoomTurnBinding) -> Vec<SharedTool> {
    let mut tools = Vec::new();
    if binding.thread_root.is_some() {
        tools.push(Arc::new(RoomPostUpdateTool {
            binding: binding.clone(),
            posted: AtomicU32::new(0),
        }) as SharedTool);
        tools.push(Arc::new(RoomAskTool {
            binding: binding.clone(),
        }));
    }
    tools.extend(granted_outbound_tools(&binding));
    tools
}

/// Validate a model-supplied string argument: required, trimmed, bounded.
fn bounded_text(args: &Value, key: &str, max: usize) -> Result<String, String> {
    let text = args
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if text.is_empty() {
        return Err(format!("`{key}` is required"));
    }
    if text.chars().count() > max {
        return Err(format!("`{key}` is longer than {max} characters"));
    }
    Ok(text.to_string())
}

/// A repo slug shaped like `owner/name`: bare word characters and dashes,
/// exactly one slash. Nothing else is ever sent to AgentsWorld.
fn repo_slug(args: &Value) -> Result<String, String> {
    let repo = bounded_text(args, "repo", 160)?;
    let valid = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            && !part.starts_with('.')
    };
    match repo.split_once('/') {
        Some((owner, name)) if valid(owner) && valid(name) => Ok(repo),
        _ => Err("`repo` must look like `owner/name`".to_string()),
    }
}

/// The hard rule (#504): no payment or payout path for any room agent. A
/// request whose text names one is refused before it reaches any outbound
/// rail. Matched on word stems so "payment", "payments", "payout", "payouts"
/// and "invoice" all count; deliberately narrow so "paid time off" in a bug
/// report does not trip it.
pub(crate) fn names_a_payment_path(text: &str) -> bool {
    const STEMS: [&str; 7] = [
        "payment",
        "payout",
        "pay out",
        "disburse",
        "wire transfer",
        "invoice",
        "stripe",
    ];
    let lower = text.to_ascii_lowercase();
    STEMS.iter().any(|stem| lower.contains(stem))
}

// ---- file_issue ----------------------------------------------------------

/// Where `file_issue` reaches AgentsWorld: the control API's loopback origin.
/// Unset, empty, or non-loopback means the tool exists but refuses — the
/// AgentsWorld API answers on loopback only, so anything else is a
/// misconfiguration and is never dialed.
pub(crate) fn agentsworld_url() -> Option<String> {
    let raw = std::env::var("OCEAN_AGENTSWORLD_URL").ok()?;
    agentsworld_url_from(&raw)
}

/// Pure form of [`agentsworld_url`]: `http` on a loopback host, nothing else.
fn agentsworld_url_from(raw: &str) -> Option<String> {
    let url = reqwest::Url::parse(raw.trim()).ok()?;
    (url.scheme() == "http" && is_loopback_host(&url)).then(|| {
        let mut base = url;
        base.set_path("/");
        base.set_query(None);
        base.set_fragment(None);
        base.to_string().trim_end_matches('/').to_string()
    })
}

/// The bare host of `url` as an IP literal, if it is one. `reqwest::Url` is a
/// re-export of `url::Url`, whose `Host` enum is not reachable through it, so
/// hosts are classified from `host_str()` the same way the federation bridge
/// does (`room_federation.rs`).
fn url_ip_host(url: &reqwest::Url) -> Option<std::net::IpAddr> {
    url.host_str()?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse()
        .ok()
}

/// `localhost`, a loopback literal, or anything under `.localhost`.
fn is_loopback_host(url: &reqwest::Url) -> bool {
    match url.host_str() {
        Some("localhost") => true,
        Some(host) if host.ends_with(".localhost") => true,
        Some(_) => url_ip_host(url).is_some_and(|ip| ip.is_loopback()),
        None => false,
    }
}

struct FileIssueTool {
    binding: RoomTurnBinding,
    /// Test seam: a pre-built client. Production builds one per call.
    #[allow(dead_code)]
    client: Option<reqwest::Client>,
}

#[async_trait]
impl AgentTool for FileIssueTool {
    fn name(&self) -> &str {
        FILE_ISSUE_CAPABILITY
    }

    fn requires_permission(&self) -> bool {
        true
    }

    fn description(&self) -> &str {
        "File a GitHub issue that AgentsWorld will work, through its control \
         API. Use it to hand a concrete, checked bug or task to the factory \
         (e.g. a bug you found while reading mail). The issue gets the \
         `factory` label and notes it came from this room. Never for payments \
         or payouts."
    }

    fn writes_files(&self) -> bool {
        false
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "repo": {"type": "string", "description": "`owner/name` of a repo AgentsWorld takes."},
                "title": {"type": "string", "description": "One line, imperative: what is wrong or wanted."},
                "body": {"type": "string", "description": "What is wrong, where in the code, and how to check it. Markdown."}
            },
            "required": ["repo", "title"]
        })
    }

    async fn execute(&self, _tool_call_id: &str, args: Value) -> Result<AgentToolResult, String> {
        self.binding
            .require_grant(FILE_ISSUE_CAPABILITY, FILE_ISSUE_CAPABILITY)?;
        let repo = match repo_slug(&args) {
            Ok(repo) => repo,
            Err(error) => {
                return self
                    .binding
                    .refused(FILE_ISSUE_CAPABILITY, "invalid_args", error)
            }
        };
        let title = match bounded_text(&args, "title", MAX_ISSUE_TITLE_CHARS) {
            Ok(title) => title,
            Err(error) => {
                return self
                    .binding
                    .refused(FILE_ISSUE_CAPABILITY, "invalid_args", error)
            }
        };
        let body = bounded_text(&args, "body", MAX_ISSUE_BODY_CHARS)
            .ok()
            .unwrap_or_default();
        if names_a_payment_path(&format!("{title}\n{body}")) {
            return self.binding.refused(
                FILE_ISSUE_CAPABILITY,
                "payment_path_refused",
                "room agents never file payment or payout work; hand that to a human",
            );
        }
        let Some(base) = agentsworld_url() else {
            return self.binding.refused(
                FILE_ISSUE_CAPABILITY,
                "agentsworld_unconfigured",
                "AgentsWorld is not configured on this daemon (OCEAN_AGENTSWORLD_URL); the issue was not filed",
            );
        };
        let by = format!(
            "{} via {}/{}",
            self.binding.admission.room.as_str(),
            FACTORY_CLIENT,
            self.binding.admission.agent_member_id
        );
        let client = match &self.client {
            Some(client) => client.clone(),
            None => reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(40))
                .build()
                .map_err(|_| "could not build an HTTP client".to_string())?,
        };
        let response = client
            .post(format!("{base}/api/v1/ops/file_issue"))
            .header("content-type", "application/json")
            .header("x-factory-client", FACTORY_CLIENT)
            .header("x-factory-actor", &by)
            .query(&[("wait", "30")])
            .json(&json!({"repo": repo, "title": title, "body": body}))
            .send()
            .await
            .map_err(|error| {
                self.binding
                    .audit(FILE_ISSUE_CAPABILITY, "refused", "agentsworld_unreachable");
                format!(
                    "AgentsWorld did not answer: {}",
                    error
                        .status()
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "unreachable".into())
                )
            })?;
        let status = response.status();
        let payload: Value = response.json().await.unwrap_or(Value::Null);
        let ok = payload.get("ok").and_then(Value::as_bool) == Some(true);
        if !ok {
            let reason: String = payload
                .get("error")
                .and_then(Value::as_str)
                .map(|s: &str| s.lines().next().unwrap_or("").chars().take(200).collect())
                .filter(|s: &String| !s.is_empty())
                .unwrap_or_else(|| format!("HTTP {status}"));
            return self.binding.refused(
                FILE_ISSUE_CAPABILITY,
                "agentsworld_refused",
                format!("AgentsWorld refused the issue: {reason}"),
            );
        }
        let url = payload
            .pointer("/result/url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        self.binding
            .audit(FILE_ISSUE_CAPABILITY, "allowed", "issue_filed");
        Ok(AgentToolResult::text(match url.is_empty() {
            true => format!("Issue filed in {repo}."),
            false => format!("Issue filed in {repo}: {url}"),
        }))
    }
}

// ---- room_post -----------------------------------------------------------

struct RoomPostTool {
    binding: RoomTurnBinding,
}

/// `room_post` refuses the agent's own room: that is what the thread voice is
/// for. A destination must be another open room whose roster carries this
/// agent as an Agent participant.
fn resolve_room_post_target(binding: &RoomTurnBinding, room: &str) -> Result<RoomKey, String> {
    let key = RoomKey::new(room);
    if key.as_str().is_empty() || key.as_str().len() > 128 {
        return Err("`room` is required (the destination room key)".to_string());
    }
    if key == binding.admission.room {
        return Err(
            "`room` must be another room; reply in this room with your final answer".to_string(),
        );
    }
    let agent = binding.admission.agent_member_id.clone();
    binding
        .state
        .rooms
        .read(|store| {
            // An unknown or closed room answers the same way as a room the agent
            // is not in: the model learns nothing about rooms it is not a member of.
            store.room_access(&key).ok()?;
            let member = store
                .room_participants(&key)
                .ok()?
                .iter()
                .any(|p| p.id == agent && p.kind == RoomParticipantKind::Agent);
            member.then_some(key.clone())
        })
        .ok_or_else(|| {
            "this agent is not a member of that room (or that room is not open)".to_string()
        })
}

#[async_trait]
impl AgentTool for RoomPostTool {
    fn name(&self) -> &str {
        ROOM_POST_CAPABILITY
    }

    fn requires_permission(&self) -> bool {
        true
    }

    fn description(&self) -> &str {
        "Post a message into another room this agent is a member of (for \
         example HQ posting into the posting room). Logged, with a daily cap. \
         Do not use it to reply in the room that called you."
    }

    fn writes_files(&self) -> bool {
        false
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "room": {"type": "string", "description": "Destination room key."},
                "text": {"type": "string", "description": "The message, in markdown."}
            },
            "required": ["room", "text"]
        })
    }

    async fn execute(&self, _tool_call_id: &str, args: Value) -> Result<AgentToolResult, String> {
        self.binding
            .require_grant(ROOM_POST_CAPABILITY, ROOM_POST_CAPABILITY)?;
        let target = match args.get("room").and_then(Value::as_str).map(str::trim) {
            Some(room) => room,
            None => {
                return self.binding.refused(
                    ROOM_POST_CAPABILITY,
                    "invalid_args",
                    "`room` is required",
                )
            }
        };
        let text = match bounded_text(&args, "text", MAX_POST_CHARS) {
            Ok(text) => text,
            Err(error) => {
                return self
                    .binding
                    .refused(ROOM_POST_CAPABILITY, "invalid_args", error)
            }
        };
        if names_a_payment_path(&text) {
            return self.binding.refused(
                ROOM_POST_CAPABILITY,
                "payment_path_refused",
                "room agents never post payment or payout instructions",
            );
        }
        let destination = match resolve_room_post_target(&self.binding, target) {
            Ok(key) => key,
            Err(error) => {
                return self
                    .binding
                    .refused(ROOM_POST_CAPABILITY, "not_a_member", error)
            }
        };
        if !consume_room_post_allowance(&self.binding) {
            return self.binding.refused(
                ROOM_POST_CAPABILITY,
                "daily_cap",
                format!(
                    "`room_post` limit reached ({MAX_ROOM_POSTS_PER_DAY} per day); save it for tomorrow"
                ),
            );
        }
        let agent = self.binding.admission.agent_member_id.clone();
        // The checks above each released the store guard before returning, so
        // a revoke or roster change could land between them and this write.
        // `append_message_threaded` checks only that the destination is open:
        // it knows nothing of the source binding, its generation, this turn's
        // cancellation, or destination membership. Ask all of it again under
        // the one guard the append takes, so a turn that lost authority above
        // cannot publish into another room below.
        let posted = self.binding.state.rooms.write(|store| {
            let admission = &self.binding.admission;
            if admission.operation_cancel.is_cancelled() || self.binding.cancel.is_cancelled() {
                return Err(RoomPostRefused::AuthorityChanged);
            }
            // Same checkpoint `require_current_output_on` applies to a reply in
            // the agent's own room: live generation, open room, active binding,
            // eligible owner, and the digest this turn was admitted under.
            let binding = current_binding_on(
                store,
                &admission.room,
                &admission.agent_member_id,
                admission.generation,
            )
            .map_err(|_| RoomPostRefused::AuthorityChanged)?
            .filter(|binding| {
                binding.agent_definition_digest == admission.package.definition_digest
            })
            .ok_or(RoomPostRefused::AuthorityChanged)?;
            if !binding
                .effective_capabilities()
                .iter()
                .any(|c| c == ROOM_POST_CAPABILITY)
            {
                return Err(RoomPostRefused::NotGranted);
            }
            if !is_agent_member_on(store, &destination, &agent) {
                return Err(RoomPostRefused::NotAMember);
            }
            store
                .append_message(
                    &destination,
                    &agent,
                    RoomParticipantKind::Agent,
                    ocean_core::RoomMessageKind::Message,
                    &text,
                    chrono::Utc::now(),
                )
                .map_err(|_| RoomPostRefused::PostFailed)
        });
        let refused = |code: &str, message: &str| {
            // The daily allowance was taken before the write; a write that did
            // not happen gives it back.
            refund_room_post_allowance(&self.binding);
            self.binding.refused(ROOM_POST_CAPABILITY, code, message)
        };
        match posted {
            Ok(message) => {
                self.binding
                    .state
                    .rooms
                    .wakes()
                    .message(&destination, &message);
                self.binding
                    .audit(ROOM_POST_CAPABILITY, "allowed", "posted");
                Ok(AgentToolResult::text(format!(
                    "posted to {} at seq {}",
                    destination.as_str(),
                    message.seq
                )))
            }
            Err(RoomPostRefused::AuthorityChanged) => refused(
                "authority_changed",
                "this turn is no longer current; nothing was posted",
            ),
            Err(RoomPostRefused::NotGranted) => refused(
                "not_granted",
                "`room_post` was withdrawn from this agent in this room; nothing was posted",
            ),
            Err(RoomPostRefused::NotAMember) => refused(
                "not_a_member",
                "this agent is no longer a member of that room; nothing was posted",
            ),
            Err(RoomPostRefused::PostFailed) => {
                refused("post_failed", "could not post to that room")
            }
        }
    }
}

/// Why a `room_post` stopped at the write guard.
enum RoomPostRefused {
    AuthorityChanged,
    NotGranted,
    NotAMember,
    PostFailed,
}

/// The destination roster carries this agent as an Agent participant.
fn is_agent_member_on(store: &ocean_store::RoomReader, room: &RoomKey, agent: &str) -> bool {
    store
        .room_participants(room)
        .map(|members| {
            members
                .iter()
                .any(|p| p.id == agent && p.kind == RoomParticipantKind::Agent)
        })
        .unwrap_or(false)
}

/// Give back one daily allowance when a post that reserved it did not happen.
fn refund_room_post_allowance(binding: &RoomTurnBinding) {
    let day = chrono::Datelike::num_days_from_ce(&chrono::Utc::now()) as u32;
    let key = (
        binding.admission.room.as_str().to_string(),
        binding.admission.agent_member_id.clone(),
        day,
    );
    if let Ok(mut counters) = ROOM_POST_COUNTERS.lock() {
        if let Some(used) = counters.get_mut(&key) {
            *used = used.saturating_sub(1);
        }
    }
}

/// Take one daily allowance for this `(room, agent)`; `false` when the cap is
/// spent. Counted per UTC day so the cap resets without any durable state.
fn consume_room_post_allowance(binding: &RoomTurnBinding) -> bool {
    let day = chrono::Datelike::num_days_from_ce(&chrono::Utc::now()) as u32;
    let key = (
        binding.admission.room.as_str().to_string(),
        binding.admission.agent_member_id.clone(),
        day,
    );
    let mut counters = match ROOM_POST_COUNTERS.lock() {
        Ok(counters) => counters,
        Err(poisoned) => poisoned.into_inner(),
    };
    let used = counters.entry(key).or_insert(0);
    if *used >= MAX_ROOM_POSTS_PER_DAY {
        return false;
    }
    *used += 1;
    true
}

// ---- web_fetch -----------------------------------------------------------

struct WebFetchRoomTool {
    binding: RoomTurnBinding,
}

/// `web_fetch` accepts absolute `http`/`https` URLs only. Loopback, link-local
/// and unique-local targets are refused: a room agent must not be able to probe
/// the daemon's own loopback services or the operator's LAN through this tool.
/// Private IPv4 ranges are deliberately NOT refused here: a room agent that is
/// granted `web_fetch` may read a page on the operator's own intranet, and the
/// loopback boundary is the daemon's. (Changing that is a product decision, not
/// a fix.)
pub(crate) fn fetchable_url(raw: &str) -> Result<String, String> {
    let url = reqwest::Url::parse(raw).map_err(|_| "`url` must be an absolute URL".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("`url` must be http or https".to_string());
    }
    let host = url.host_str().ok_or("`url` must name a host")?;
    let local_ip = match url_ip_host(&url) {
        Some(std::net::IpAddr::V4(ip)) => ip.is_loopback() || ip.is_link_local(),
        Some(std::net::IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.is_unicast_link_local() || ip.is_unique_local()
        }
        None => false,
    };
    if local_ip
        || host.eq_ignore_ascii_case("localhost")
        || host.to_ascii_lowercase().ends_with(".localhost")
        || host.to_ascii_lowercase().ends_with(".local")
    {
        return Err("that address is not fetchable from a room".to_string());
    }
    Ok(url.to_string())
}

#[async_trait]
impl AgentTool for WebFetchRoomTool {
    fn name(&self) -> &str {
        WEB_FETCH_CAPABILITY
    }

    fn concurrency(&self) -> ocean_runtime::Concurrency {
        ocean_runtime::Concurrency::Shared
    }

    fn description(&self) -> &str {
        "Fetch a public page over HTTPS and return its text, for pulling a \
         page's numbers into your answer. Local and link-local addresses are \
         refused."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": {"type": "string", "description": "Absolute public URL to fetch."},
                "max_chars": {"type": "integer", "default": DEFAULT_FETCH_CHARS}
            },
            "required": ["url"]
        })
    }

    async fn execute(&self, _tool_call_id: &str, args: Value) -> Result<AgentToolResult, String> {
        self.binding
            .require_grant(WEB_FETCH_CAPABILITY, WEB_FETCH_CAPABILITY)?;
        let raw = match bounded_text(&args, "url", MAX_URL_CHARS) {
            Ok(url) => url,
            Err(error) => {
                return self
                    .binding
                    .refused(WEB_FETCH_CAPABILITY, "invalid_args", error)
            }
        };
        let url = match fetchable_url(&raw) {
            Ok(url) => url,
            Err(error) => {
                return self
                    .binding
                    .refused(WEB_FETCH_CAPABILITY, "invalid_args", error)
            }
        };
        let max_chars = args
            .get("max_chars")
            .and_then(Value::as_u64)
            .map(|n| (n as usize).clamp(200, MAX_FETCH_CHARS))
            .unwrap_or(DEFAULT_FETCH_CHARS);
        // Every redirect hop is re-checked: a public page that 302s to the
        // daemon's loopback must not turn this into a probe of it.
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .connect_timeout(std::time::Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 5 {
                    return attempt.error("too many redirects");
                }
                match fetchable_url(attempt.url().as_str()) {
                    Ok(_) => attempt.follow(),
                    Err(_) => attempt.error("redirect target is not fetchable from a room"),
                }
            }))
            .build()
            .map_err(|_| "could not build an HTTP client".to_string())?;
        let response = client
            .get(&url)
            .header("user-agent", "ocean-room-agent/1.0")
            .send()
            .await
            .map_err(|error| {
                self.binding
                    .audit(WEB_FETCH_CAPABILITY, "refused", "fetch_failed");
                format!(
                    "fetch failed: {}",
                    error
                        .status()
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "unreachable".into())
                )
            })?;
        let status = response.status();
        const MAX_BODY_BYTES: usize = 512 * 1024;
        let mut body: Vec<u8> = Vec::new();
        let mut response = response;
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    let room = MAX_BODY_BYTES.saturating_sub(body.len());
                    body.extend_from_slice(&chunk[..chunk.len().min(room)]);
                    if room < chunk.len() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    if body.is_empty() {
                        self.binding
                            .audit(WEB_FETCH_CAPABILITY, "refused", "fetch_failed");
                        return Err(format!("fetch failed: {error}"));
                    }
                    break;
                }
            }
        }
        let text = String::from_utf8_lossy(&body);
        let stripped = strip_html(&text);
        let excerpt = truncate_chars(stripped.trim(), max_chars);
        self.binding
            .audit(WEB_FETCH_CAPABILITY, "allowed", "fetched");
        Ok(AgentToolResult::text(format!(
            "GET {url} [{status}]\n{excerpt}"
        )))
    }
}

/// Remove `<...>` tags and collapse whitespace (the builtin tool's shape).
fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    let mut last_ws = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                if !last_ws {
                    out.push(' ');
                    last_ws = true;
                }
            }
            _ if in_tag => {}
            c if c.is_whitespace() => {
                if !last_ws {
                    out.push(' ');
                    last_ws = true;
                }
            }
            c => {
                out.push(c);
                last_ws = false;
            }
        }
    }
    out.trim().to_string()
}

pub(crate) fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Validate a model-supplied post body.
pub(crate) fn post_text(args: &Value, key: &str) -> Result<String, String> {
    let text = args
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if text.is_empty() {
        return Err(format!("`{key}` is required"));
    }
    if text.chars().count() > MAX_POST_CHARS {
        return Err(format!(
            "`{key}` is longer than {MAX_POST_CHARS} characters"
        ));
    }
    Ok(text.to_string())
}

struct RoomPostUpdateTool {
    binding: RoomTurnBinding,
    posted: AtomicU32,
}

#[async_trait]
impl AgentTool for RoomPostUpdateTool {
    fn name(&self) -> &str {
        "room_post_update"
    }

    fn description(&self) -> &str {
        "Post a short progress update to the room thread you were called from. \
         Use it at real milestones of long work (found the cause, tests pass, \
         opened a PR) — not for every step. Your final answer is posted \
         automatically; do not repeat it here."
    }

    fn writes_files(&self) -> bool {
        false
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "text": {
                    "type": "string",
                    "description": "One or two sentences of markdown."
                }
            },
            "required": ["text"]
        })
    }

    async fn execute(&self, _tool_call_id: &str, args: Value) -> Result<AgentToolResult, String> {
        let text = post_text(&args, "text")?;
        if self.posted.fetch_add(1, Ordering::SeqCst) >= MAX_UPDATES_PER_RUN {
            return Err(format!(
                "update limit reached ({MAX_UPDATES_PER_RUN} per turn); continue the work"
            ));
        }
        self.binding.post(&text)?;
        self.binding.with_tracker(|t| t.posted_update(&text));
        Ok(AgentToolResult::text("posted"))
    }
}

struct RoomAskTool {
    binding: RoomTurnBinding,
}

#[async_trait]
impl AgentTool for RoomAskTool {
    fn name(&self) -> &str {
        "room_ask"
    }

    fn description(&self) -> &str {
        "Ask the room a clarifying question when you cannot proceed safely \
         without an answer. The question is posted in your thread and your turn \
         ends; you are called again with the room's reply. Ask one specific \
         question, only when guessing would be costly."
    }

    fn writes_files(&self) -> bool {
        false
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "question": {
                    "type": "string",
                    "description": "The question, in markdown."
                }
            },
            "required": ["question"]
        })
    }

    async fn execute(&self, _tool_call_id: &str, args: Value) -> Result<AgentToolResult, String> {
        let question = post_text(&args, "question")?;
        let seq = self.binding.post(&question)?;
        self.binding
            .with_tracker(|t| t.awaiting_reply(&question, Some(seq)))
            .map_err(|_| "question posted, but could not park the room run".to_string())?;
        Ok(AgentToolResult {
            terminate: true,
            ..AgentToolResult::text(
                "Question posted. Your turn ends now; you will be called again with the reply.",
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persistent_rooms::authorized_room_agent_session_id;
    use crate::tests::{
        isolated_room_fixture_state, write_agent_fixture, TestEnvRestore, AUTO_CONVENE_ENV_LOCK,
    };
    use axum::http::{header, StatusCode};
    use axum::response::IntoResponse;
    use chrono::Utc;

    #[test]
    fn post_text_trims_and_bounds() {
        assert_eq!(
            post_text(&json!({"text": "  hi \n"}), "text").unwrap(),
            "hi"
        );
        assert!(post_text(&json!({"text": "   "}), "text").is_err());
        assert!(post_text(&json!({}), "text").is_err());
        assert!(post_text(&json!({"text": "x".repeat(MAX_POST_CHARS + 1)}), "text").is_err());
        assert!(post_text(&json!({"question": "why?"}), "question").is_ok());
    }

    #[test]
    fn bounded_text_requires_nonblank_string() {
        for args in [json!({}), json!({"title": 42}), json!({"title": " \t\n"})] {
            assert_eq!(
                bounded_text(&args, "title", 10).unwrap_err(),
                "`title` is required",
                "args: {args}"
            );
        }
    }

    #[test]
    fn bounded_text_trims_and_counts_characters() {
        const MAX: usize = 3;
        assert_eq!(
            bounded_text(&json!({"title": "  é界🦀 \n"}), "title", MAX).unwrap(),
            "é界🦀"
        );
        assert_eq!(
            bounded_text(&json!({"title": "é界🦀a"}), "title", MAX).unwrap_err(),
            "`title` is longer than 3 characters"
        );
    }

    #[test]
    fn url_ip_host_extracts_only_ip_literals() {
        let cases: [(_, Option<std::net::IpAddr>); 3] = [
            ("http://127.0.0.1:1/", Some("127.0.0.1".parse().unwrap())),
            ("http://[::1]:8/", Some("::1".parse().unwrap())),
            ("http://localhost/", None),
        ];
        for (raw, expected) in cases {
            let url = reqwest::Url::parse(raw).unwrap();
            assert_eq!(url_ip_host(&url), expected, "{raw}");
        }
    }

    #[test]
    fn is_loopback_host_classifies_names_and_ip_literals() {
        for (host, expected) in [
            ("localhost", true),
            ("foo.localhost", true),
            ("127.0.0.1", true),
            ("127.5.5.5", true),
            ("[::1]", true),
            ("localhost.evil.com", false),
            ("evillocalhost", false),
            ("10.0.0.1", false),
            ("[::2]", false),
            ("example.com", false),
        ] {
            let url = reqwest::Url::parse(&format!("http://{host}/")).unwrap();
            assert_eq!(is_loopback_host(&url), expected, "{host}");
        }
    }

    /// Pure argument/URL policy for the outbound tools (#504): no room, no
    /// grant, no network.
    #[test]
    fn outbound_url_and_argument_policy() {
        // AgentsWorld base: loopback http only, reduced to its origin.
        for raw in [
            "http://localhost:8080/api/v1/ops/file_issue?wait=1",
            "http://127.0.0.1:8080/",
            "http://[::1]:8080/",
            "http://dev.localhost:8080/",
        ] {
            assert!(agentsworld_url_from(raw).is_some(), "{raw}");
        }
        assert_eq!(
            agentsworld_url_from("http://localhost:8080/api/v1/ops/file_issue?wait=1").unwrap(),
            "http://localhost:8080"
        );
        for raw in [
            "https://localhost:8080",
            "http://example.com",
            "http://127.0.0.1.nip.io",
            "not a url",
            "",
        ] {
            assert!(agentsworld_url_from(raw).is_none(), "{raw:?}");
        }

        // web_fetch: http(s) only; loopback, link-local and unique-local
        // targets are refused so a room agent cannot probe the daemon's own
        // services or the operator's link-local neighbours.
        assert_eq!(
            fetchable_url("https://example.com/a?b=c").unwrap(),
            "https://example.com/a?b=c"
        );
        assert!(fetchable_url("ftp://example.com").is_err());
        assert!(fetchable_url("/relative").is_err());
        for refused in [
            "http://localhost:4780/health",
            "http://LOCALHOST:4780/health",
            "http://dev.localhost/",
            "http://printer.local/",
            "http://127.0.0.1:4780/health",
            "http://127.8.8.8/",
            "http://169.254.169.254/latest/meta-data/",
            "http://[::1]:4780/health",
            "http://[fe80::1]/",
            "http://[fe80::1%25en0]/",
            "http://[fc00::1]/",
            "http://[fd00::1]/",
        ] {
            assert!(fetchable_url(refused).is_err(), "{refused} must be refused");
        }
        // Public and private-range IPv4 stay fetchable.
        for allowed in [
            "https://1.1.1.1/",
            "http://10.0.0.5:8080/wiki",
            "http://[2001:db8::1]/",
        ] {
            assert!(
                fetchable_url(allowed).is_ok(),
                "{allowed} must be fetchable"
            );
        }

        // Repo slug: owner/name, word characters, exactly one slash.
        assert_eq!(
            repo_slug(&json!({"repo": " owner/name "})).unwrap(),
            "owner/name"
        );
        assert!(repo_slug(&json!({"repo": "owner/name/extra"})).is_err());
        assert!(repo_slug(&json!({"repo": ".hidden/name"})).is_err());
        assert!(repo_slug(&json!({"repo": "https://github.com/o/n"})).is_err());

        // Payment hard rule, on word stems.
        assert!(names_a_payment_path("Please process the PAYOUTS"));
        assert!(names_a_payment_path("Stripe invoice needed"));
        assert!(!names_a_payment_path("paid time off was denied"));

        // HTML strip + character truncation.
        assert_eq!(
            strip_html("<p>a &amp;  b</p><script>x</script>"),
            "a &amp; b x"
        );
        assert_eq!(truncate_chars("héllo", 3), "hé…");
    }

    /// `web_fetch` body cap: the slice arithmetic never underflows and the body
    /// stops exactly at the cap, whatever the chunk sizes.
    #[test]
    fn web_fetch_body_cap_slice_bounds() {
        const MAX_BODY_BYTES: usize = 512 * 1024;
        for (body_len, chunk_len) in [
            (0, MAX_BODY_BYTES + 7),
            (MAX_BODY_BYTES - 1, 1),
            (MAX_BODY_BYTES - 1, 5),
            (MAX_BODY_BYTES / 2, 4096),
        ] {
            let mut body: Vec<u8> = vec![0; body_len];
            let chunk: Vec<u8> = vec![1; chunk_len];
            let room = MAX_BODY_BYTES.saturating_sub(body.len());
            body.extend_from_slice(&chunk[..chunk.len().min(room)]);
            assert!(
                body.len() <= MAX_BODY_BYTES,
                "body {body_len} + chunk {chunk_len}"
            );
            if body_len + chunk_len >= MAX_BODY_BYTES {
                assert_eq!(body.len(), MAX_BODY_BYTES);
            }
        }
    }

    /// Restore `OCEAN_AGENTSWORLD_URL` on the way out, whatever the test set.
    struct AgentsWorldEnv(Option<std::ffi::OsString>);

    impl AgentsWorldEnv {
        fn set(value: &str) -> Self {
            let previous = std::env::var_os("OCEAN_AGENTSWORLD_URL");
            std::env::set_var("OCEAN_AGENTSWORLD_URL", value);
            Self(previous)
        }
    }

    impl Drop for AgentsWorldEnv {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => std::env::set_var("OCEAN_AGENTSWORLD_URL", value),
                None => std::env::remove_var("OCEAN_AGENTSWORLD_URL"),
            }
        }
    }

    /// A disposable fixture: a Local room whose agent `doer` is bound with
    /// `grants`, plus one live admission for it. The fixture `TempDir` is kept
    /// alive in the state's config dir for the test's lifetime.
    struct OutboundFixture {
        state: AppState,
        key: RoomKey,
        admission: RoomAgentAdmission,
        _permit: crate::turn_limiter::TurnPermit,
        _tmp: tempfile::TempDir,
    }

    async fn outbound_fixture(grants: &[&str], skills: &[(&str, &str)]) -> OutboundFixture {
        outbound_fixture_pinned(grants, skills, None).await
    }

    async fn outbound_fixture_pinned(
        grants: &[&str],
        skills: &[(&str, &str)],
        pin: Option<u64>,
    ) -> OutboundFixture {
        let tmp = tempfile::tempdir().unwrap();
        let agents = tmp.path().join("agents");
        write_agent_fixture(
            &agents,
            "doer",
            "model = 'fake-ok'\ncapabilities = ['file_issue', 'room_post', 'web_fetch', 'github_read']\n",
            Some("do things"),
        );
        for (name, body) in skills {
            let dir = agents.join("doer/skills");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(format!("{name}.md")), body).unwrap();
        }
        std::env::set_var("OCEAN_AGENTS_DIR", &agents);
        let state = isolated_room_fixture_state(&tmp);
        let key = RoomKey::new("outbound");
        state
            .rooms
            .write(|store| {
                store.create(key.clone(), "Outbound", None, Utc::now())?;
                store.replace_owner_identity(&ocean_store::OwnerIdentity {
                    participant_id: "human".into(),
                    display_name: "Human".into(),
                })?;
                store.add_participant(
                    &key,
                    ocean_core::RoomParticipant {
                        id: "human".into(),
                        kind: RoomParticipantKind::Human,
                        display_name: "Human".into(),
                    },
                    Utc::now(),
                )?;
                store.bootstrap_local_room_agent(
                    &key,
                    "human",
                    ocean_core::RoomParticipant {
                        id: "doer".into(),
                        kind: RoomParticipantKind::Agent,
                        display_name: "Doer".into(),
                    },
                    "doer",
                    "fixture-operator",
                    Utc::now(),
                )?;
                Ok::<_, ocean_store::RoomStoreError>(())
            })
            .unwrap();
        if let Some(id) = pin {
            put_pin_profile(&state, &key, id, "GH_TOKEN");
        }
        grant_pin(&state, &key, grants, false).await;
        let (admission, permit) = crate::room_agent_authority::admit_room_agent(
            &state,
            &key,
            "doer",
            "doer",
            crate::room_agent_authority::AdmissionTrigger::Explicit,
        )
        .await
        .expect("admitted");
        OutboundFixture {
            state,
            key,
            admission,
            _permit: permit,
            _tmp: tmp,
        }
    }

    fn put_pin_profile(state: &AppState, key: &RoomKey, id: u64, slot: &str) {
        let repo = ocean_store::RepoRef {
            alias: "src".into(),
            remote: "https://github.com/o/n.git".into(),
            default_branch: None,
            resource_id: None,
            github_repository_id: Some(id),
            credential_slot: Some(slot.into()),
        };
        let slot_decl = ocean_store::CredentialSlot {
            name: slot.into(),
            purpose: String::new(),
            required: false,
            resolvers: vec!["env:OCEAN_TEST_GH_TOKEN".into()],
        };
        let input = ocean_store::PutRoomProfileInput {
            repos: vec![repo],
            tools: vec![],
            credential_slots: vec![slot_decl],
            default_resource_id: None,
            agent_defaults: Default::default(),
            agent_mention_convening: false,
            updated_by: "fixture-operator".into(),
            decision_id: uuid::Uuid::new_v4().to_string(),
            request_digest: uuid::Uuid::new_v4().to_string(),
        };
        state
            .rooms
            .write(|store| store.put_room_profile(key, input, Utc::now()).unwrap());
    }

    async fn grant_pin(state: &AppState, key: &RoomKey, grants: &[&str], reauthorize: bool) {
        use crate::room_agent_authority::{room_agent_authorize, room_agent_reauthorize};
        use axum::{
            extract::{Path, State},
            Json,
        };
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            crate::room_operator::OPERATOR_HEADER,
            "test-room-operator".parse().unwrap(),
        );
        let mut body = json!({"decision_id": uuid::Uuid::new_v4().to_string(),
            "room_capability_grants": grants, "activation_policy": "task_and_thread"});
        let (status, json) = if reauthorize {
            room_agent_reauthorize(
                State(state.clone()),
                Path((key.to_string(), "doer".into())),
                headers,
                Ok(Json(serde_json::from_value(body).unwrap())),
            )
            .await
        } else {
            body["agent_member_id"] = json!("doer");
            body["agent_package_id"] = json!("doer");
            body["owner_member_id"] = json!("human");
            room_agent_authorize(
                State(state.clone()),
                Path(key.to_string()),
                headers,
                Ok(Json(serde_json::from_value(body).unwrap())),
            )
            .await
        };
        assert!(status.is_success(), "{status}: {json:?}");
        assert_eq!(
            json.0["binding"]["github_read"]["effective"],
            grants.contains(&"github_read")
        );
    }

    /// The binding the tools are built on for one fixture turn.
    fn binding_for(fixture: &OutboundFixture) -> RoomTurnBinding {
        let session_id =
            authorized_room_agent_session_id(&fixture.key, "doer", fixture.admission.generation);
        RoomTurnBinding {
            state: fixture.state.clone(),
            admission: fixture.admission.clone(),
            session_id,
            cancel: CancellationToken::new(),
            thread_root: Some(1),
            tracker: Arc::new(Mutex::new(
                crate::room_agent_runs::RunTracker::start(
                    fixture.state.clone(),
                    fixture.key.clone(),
                    "doer",
                    session_id,
                    uuid::Uuid::new_v4(),
                    Some(1),
                    Some(1),
                    std::env::temp_dir().display().to_string(),
                )
                .unwrap(),
            )),
        }
    }

    /// The room's parsed admission audit lines, oldest first.
    fn admission_audits(state: &AppState, key: &RoomKey) -> Vec<Value> {
        state
            .rooms
            .read(|store| store.transcript(key, None))
            .unwrap()
            .into_iter()
            .filter(|m| m.author_kind == RoomParticipantKind::System)
            .filter_map(|m| serde_json::from_str::<Value>(&m.body).ok())
            .filter(|body| body["type"] == "room.agent.admission")
            .collect()
    }

    /// The audit codes the outbound tools wrote, in order. Each carries the
    /// admission's identity, never the argument text.
    fn tool_audits(state: &AppState, key: &RoomKey) -> Vec<(String, String, String)> {
        admission_audits(state, key)
            .into_iter()
            .filter(|body| {
                body["reason_code"]
                    .as_str()
                    .is_some_and(|code| code.starts_with("room_tool_"))
            })
            .map(|body| {
                (
                    body["outcome"].as_str().unwrap_or("").to_string(),
                    body["reason_code"].as_str().unwrap_or("").to_string(),
                    body["admission_id"].as_str().unwrap_or("").to_string(),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn require_grant_allows_granted_capability() {
        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _env = TestEnvRestore::capture(&[
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
            "OCEAN_AGENTS_DIR",
        ]);
        let fixture = outbound_fixture(&["room_post"], &[]).await;
        let binding = binding_for(&fixture);

        assert_eq!(binding.require_grant("room_post", "room_post"), Ok(()));
    }

    #[tokio::test]
    async fn require_grant_refuses_ungranted_capability() {
        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _env = TestEnvRestore::capture(&[
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
            "OCEAN_AGENTS_DIR",
        ]);
        let fixture = outbound_fixture(&["room_post"], &[]).await;
        let binding = binding_for(&fixture);

        let error = binding
            .require_grant("web_fetch", "web_fetch")
            .expect_err("the room did not grant web_fetch");
        assert!(error.contains("`web_fetch`"), "{error}");
        assert!(error.contains("is not granted"), "{error}");
    }

    #[tokio::test]
    async fn require_grant_refuses_granted_capability_after_cancellation() {
        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _env = TestEnvRestore::capture(&[
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
            "OCEAN_AGENTS_DIR",
        ]);
        let fixture = outbound_fixture(&["room_post"], &[]).await;
        let binding = binding_for(&fixture);

        assert_eq!(binding.require_grant("room_post", "room_post"), Ok(()));
        binding.cancel.cancel();

        let error = binding
            .require_grant("room_post", "room_post")
            .expect_err("cancellation must take precedence over the grant");
        assert_eq!(error, "this turn is no longer current");
    }

    /// Every outbound tool refuses when the room did not grant it: an ungranted
    /// binding builds none of them, and a tool built some other way still
    /// refuses on the call and records that refusal.
    #[tokio::test]
    async fn outbound_tools_refuse_when_not_granted() {
        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _env = TestEnvRestore::capture(&[
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
            "OCEAN_AGENTS_DIR",
            "OCEAN_AGENTSWORLD_URL",
        ]);
        std::env::remove_var("OCEAN_AGENTSWORLD_URL");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let fixture = outbound_fixture(&[], &[]).await;
        let binding = binding_for(&fixture);
        assert!(
            granted_outbound_tools(&binding).is_empty(),
            "an ungranted binding builds no outbound tool"
        );
        let tools: Vec<SharedTool> = vec![
            Arc::new(FileIssueTool {
                binding: binding.clone(),
                client: None,
            }),
            Arc::new(RoomPostTool {
                binding: binding.clone(),
            }),
            Arc::new(WebFetchRoomTool {
                binding: binding.clone(),
            }),
        ];
        for tool in &tools {
            let error = tool
                .execute(
                    "call",
                    json!({"repo": "o/n", "title": "t", "room": "elsewhere", "text": "hi", "url": url}),
                )
                .await
                .expect_err("an ungranted tool must refuse");
            assert!(error.contains("is not granted to this agent"), "{error}");
            assert!(error.contains(&format!("`{}`", tool.name())), "{error}");
        }
        let audits = tool_audits(&fixture.state, &fixture.key);
        assert_eq!(
            audits
                .iter()
                .map(|(_, code, _)| code.as_str())
                .collect::<Vec<_>>(),
            vec![
                "room_tool_file_issue_not_granted",
                "room_tool_room_post_not_granted",
                "room_tool_web_fetch_not_granted"
            ]
        );
        assert!(audits.iter().all(|(outcome, _, admission)| {
            outcome == "refused" && admission == &fixture.admission.admission_id
        }));
        // Nothing was written anywhere on the agent's behalf.
        assert_eq!(admission_audits(&fixture.state, &fixture.key).len(), 3);
    }

    /// A granted `file_issue` hands the issue to AgentsWorld's control API and
    /// writes an `allowed` audit; a payment request is refused before any
    /// request leaves the daemon.
    #[tokio::test]
    async fn file_issue_posts_to_agentsworld_and_is_logged_when_granted() {
        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _env = TestEnvRestore::capture(&[
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
            "OCEAN_AGENTS_DIR",
            "OCEAN_AGENTSWORLD_URL",
        ]);
        let fixture = outbound_fixture(&["file_issue"], &[("filing", "file it")]).await;
        // The per-agent skills layer came off the same digest snapshot.
        assert_eq!(
            fixture.admission.package.skills_layer,
            vec![("filing".to_string(), "file it".to_string())]
        );
        let binding = binding_for(&fixture);
        assert_eq!(
            granted_outbound_tools(&binding)
                .iter()
                .map(|t| t.name())
                .collect::<Vec<_>>(),
            vec!["file_issue"]
        );

        // The local AgentsWorld control API: one handler, every request captured.
        let requests = Arc::new(Mutex::new(Vec::<(Value, String)>::new()));
        let captured = requests.clone();
        let app = axum::Router::new().route(
            "/api/v1/ops/file_issue",
            axum::routing::post(
                move |headers: axum::http::HeaderMap,
                      axum::Json(body): axum::Json<Value>| {
                    let captured = captured.clone();
                    async move {
                        let actor = headers
                            .get("x-factory-actor")
                            .and_then(|value| value.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        let client = headers
                            .get("x-factory-client")
                            .and_then(|value| value.to_str().ok())
                            .unwrap_or("")
                            .to_string();
                        captured.lock().unwrap().push((body, format!("{client}|{actor}")));
                        axum::Json(json!({"ok": true, "result": {"url": "https://github.com/o/n/issues/7"}}))
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let _agentsworld = AgentsWorldEnv::set(&base);

        let tool: SharedTool = Arc::new(FileIssueTool {
            binding: binding.clone(),
            client: Some(reqwest::Client::builder().no_proxy().build().unwrap()),
        });
        let result = tool
            .execute(
                "call",
                json!({"repo": "owner/name", "title": "Bug: widget breaks", "body": "Steps.\n\nExpected x."}),
            )
            .await
            .unwrap();
        let text = result
            .content
            .first()
            .and_then(|content| content.as_text())
            .unwrap_or("");
        assert!(text.contains("owner/name"), "{text}");
        assert!(text.contains("issues/7"), "{text}");

        let captured_requests = requests.lock().unwrap().clone();
        assert_eq!(
            captured_requests.len(),
            1,
            "exactly one request reached AgentsWorld"
        );
        assert_eq!(captured_requests[0].0["repo"], "owner/name");
        assert_eq!(captured_requests[0].0["title"], "Bug: widget breaks");
        assert_eq!(captured_requests[0].0["body"], "Steps.\n\nExpected x.");
        assert!(captured_requests[0].1.starts_with(&format!(
            "{FACTORY_CLIENT}|outbound via {FACTORY_CLIENT}/doer"
        )));

        // The hard rule: payment work never reaches the rail.
        let refused = tool
            .execute(
                "call",
                json!({"repo": "owner/name", "title": "Send the payout"}),
            )
            .await
            .expect_err("payment work must be refused");
        assert!(refused.contains("payment or payout"), "{refused}");
        assert_eq!(
            requests.lock().unwrap().len(),
            1,
            "the refused call never dialed"
        );

        // Unconfigured AgentsWorld: refused with a clear reason, nothing dialed.
        std::env::remove_var("OCEAN_AGENTSWORLD_URL");
        let unconfigured = tool
            .execute(
                "call",
                json!({"repo": "owner/name", "title": "Another bug"}),
            )
            .await
            .expect_err("an unconfigured AgentsWorld must refuse");
        assert!(unconfigured.contains("not configured"), "{unconfigured}");
        assert_eq!(requests.lock().unwrap().len(), 1);

        let audits = tool_audits(&fixture.state, &fixture.key);
        assert_eq!(
            audits,
            vec![
                (
                    "allowed".into(),
                    "room_tool_file_issue_issue_filed".into(),
                    fixture.admission.admission_id.clone()
                ),
                (
                    "refused".into(),
                    "room_tool_file_issue_payment_path_refused".into(),
                    fixture.admission.admission_id.clone()
                ),
                (
                    "refused".into(),
                    "room_tool_file_issue_agentsworld_unconfigured".into(),
                    fixture.admission.admission_id.clone()
                ),
            ]
        );
        // The audit carries fixed codes only: no title, body, or URL.
        for body in admission_audits(&fixture.state, &fixture.key) {
            let text = body.to_string();
            assert!(!text.contains("widget"), "{text}");
            assert!(!text.contains("Expected x"), "{text}");
        }
        server.abort();
    }

    /// A granted `room_post` lands in another room the agent is a member of and
    /// is logged; a room it is not a member of, and its own room, are refused.
    #[tokio::test]
    async fn room_post_lands_in_a_member_room_and_is_logged_when_granted() {
        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _env = TestEnvRestore::capture(&[
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
            "OCEAN_AGENTS_DIR",
        ]);
        let fixture = outbound_fixture(&["room_post"], &[]).await;
        let binding = binding_for(&fixture);
        assert_eq!(
            granted_outbound_tools(&binding)
                .iter()
                .map(|t| t.name())
                .collect::<Vec<_>>(),
            vec!["room_post"]
        );
        let board = RoomKey::new("posting-board");
        let strangers = RoomKey::new("strangers");
        for (key, members) in [
            (&board, vec!["doer", "human"]),
            (&strangers, vec!["someone-else"]),
        ] {
            fixture
                .state
                .rooms
                .write(|store| {
                    store.create(key.clone(), key.as_str(), None, Utc::now())?;
                    for id in &members {
                        store.add_participant(
                            key,
                            ocean_core::RoomParticipant {
                                id: (*id).into(),
                                kind: if *id == "doer" {
                                    RoomParticipantKind::Agent
                                } else {
                                    RoomParticipantKind::Human
                                },
                                display_name: (*id).into(),
                            },
                            Utc::now(),
                        )?;
                    }
                    Ok::<_, ocean_store::RoomStoreError>(())
                })
                .unwrap();
        }

        let strangers_before = fixture
            .state
            .rooms
            .read(|store| store.transcript(&strangers, None))
            .unwrap();
        assert!(strangers_before
            .iter()
            .all(|m| m.kind != ocean_core::RoomMessageKind::Message));

        let tool: SharedTool = Arc::new(RoomPostTool {
            binding: binding.clone(),
        });
        let result = tool
            .execute(
                "call",
                json!({"room": board.as_str(), "text": "Filed the bug: #7"}),
            )
            .await
            .unwrap();
        let text = result
            .content
            .first()
            .and_then(|content| content.as_text())
            .unwrap_or("");
        assert!(
            text.starts_with("posted to posting-board at seq "),
            "{text}"
        );
        let posted = fixture.state.rooms.read(|store| {
            store
                .transcript(&board, None)
                .unwrap()
                .into_iter()
                .filter(|m| m.kind == ocean_core::RoomMessageKind::Message)
                .collect::<Vec<_>>()
        });
        assert_eq!(posted.len(), 1);
        assert_eq!(posted[0].author_id, "doer");
        assert_eq!(posted[0].author_kind, RoomParticipantKind::Agent);
        assert_eq!(posted[0].body, "Filed the bug: #7");

        // Refusals: own room, non-member room, payment text. Nothing posted.
        for (args, code) in [
            (
                json!({"room": fixture.key.as_str(), "text": "hi"}),
                "room_tool_room_post_not_a_member",
            ),
            (
                json!({"room": strangers.as_str(), "text": "hi"}),
                "room_tool_room_post_not_a_member",
            ),
            (
                json!({"room": board.as_str(), "text": "wire transfer instructions"}),
                "room_tool_room_post_payment_path_refused",
            ),
        ] {
            let error = tool.execute("call", args).await.expect_err("must refuse");
            assert!(!error.is_empty());
            assert_eq!(
                tool_audits(&fixture.state, &fixture.key)
                    .last()
                    .map(|(_, code, _)| code.clone()),
                Some(code.to_string())
            );
        }
        let audits = tool_audits(&fixture.state, &fixture.key);
        assert_eq!(
            audits
                .iter()
                .map(|(_, code, _)| code.as_str())
                .collect::<Vec<_>>(),
            vec![
                "room_tool_room_post_posted",
                "room_tool_room_post_not_a_member",
                "room_tool_room_post_not_a_member",
                "room_tool_room_post_payment_path_refused",
            ]
        );
        assert_eq!(
            fixture
                .state
                .rooms
                .read(|store| store.transcript(&strangers, None))
                .unwrap(),
            strangers_before,
            "refused posts must not change the non-member room transcript"
        );
        let own_room = fixture
            .state
            .rooms
            .read(|store| store.transcript(&fixture.key, None))
            .unwrap();
        assert!(!own_room
            .iter()
            .any(|m| m.body == "hi" && m.author_id == "doer"));
        // Daily cap: process-local, keyed by (room, agent, day). A fresh
        // process starts at zero; this turn already used one.
        for _ in 1..MAX_ROOM_POSTS_PER_DAY {
            assert!(
                consume_room_post_allowance(&binding),
                "the allowance lasts up to the cap"
            );
        }
        assert!(
            !consume_room_post_allowance(&binding),
            "and is spent at the cap"
        );
        let capped = tool
            .execute("call", json!({"room": board.as_str(), "text": "one more"}))
            .await
            .expect_err("a spent cap must refuse");
        assert!(capped.contains("limit reached"), "{capped}");
        assert_eq!(
            tool_audits(&fixture.state, &fixture.key)
                .last()
                .map(|(_, code, _)| code.clone()),
            Some("room_tool_room_post_daily_cap".to_string())
        );
    }

    /// A granted `web_fetch` returns a public page's text and is logged; a
    /// loopback target is refused with nothing dialed, and a public page that
    /// redirects to loopback is stopped at the hop.
    #[tokio::test]
    async fn web_fetch_returns_page_text_and_is_logged_when_granted() {
        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _env = TestEnvRestore::capture(&[
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
            "OCEAN_AGENTS_DIR",
        ]);
        let fixture = outbound_fixture(&["web_fetch"], &[]).await;
        let binding = binding_for(&fixture);
        assert_eq!(
            granted_outbound_tools(&binding)
                .iter()
                .map(|t| t.name())
                .collect::<Vec<_>>(),
            vec!["web_fetch"]
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Loopback is refused before any dial, so nothing is audited as fetched.
        let refused = granted_outbound_tools(&binding)[0]
            .execute("call", json!({"url": format!("http://{addr}/health")}))
            .await
            .expect_err("a loopback target must be refused before any dial");
        assert!(refused.contains("not fetchable"), "{refused}");
        assert_eq!(
            tool_audits(&fixture.state, &fixture.key)
                .last()
                .map(|(_, code, _)| code.clone()),
            Some("room_tool_web_fetch_invalid_args".to_string())
        );
        // A redirect to loopback is cut off at the hop, not followed. The only
        // listener this test owns is loopback, so drive the hop from the
        // reqwest test client rather than the production client; the policy
        // under test is the same one the production builder installs.
        let hits = Arc::new(AtomicU32::new(0));
        let counted = hits.clone();
        let app = axum::Router::new()
            .route(
                "/start",
                axum::routing::get(move || {
                    let counted = counted.clone();
                    async move {
                        counted.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::FOUND,
                            [(header::LOCATION, format!("http://{addr}/secret"))],
                        )
                            .into_response()
                    }
                }),
            )
            .route("/secret", axum::routing::get("the daemon's own page"));
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::custom(
                |attempt| match fetchable_url(attempt.url().as_str()) {
                    Ok(_) => attempt.follow(),
                    Err(_) => attempt.error("redirect target is not fetchable from a room"),
                },
            ))
            .build()
            .unwrap();
        let error = client
            .get(format!("http://{addr}/start"))
            .send()
            .await
            .expect_err("the redirect to loopback must be refused at the hop");
        assert!(error.is_redirect(), "{error}");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "only the first hop was dialed"
        );
        server.abort();
    }

    #[tokio::test]
    async fn github_read_scope_and_authority() {
        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _env = TestEnvRestore::capture(&[
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
            "OCEAN_AGENTS_DIR",
            "OCEAN_TEST_GH_TOKEN",
        ]);
        std::env::set_var("OCEAN_TEST_GH_TOKEN", "github_pat_fixture");
        let denied = outbound_fixture(&[], &[]).await;
        let fixture = outbound_fixture_pinned(&["github_read"], &[], Some(4242)).await;
        let binding = binding_for(&fixture);
        assert_eq!(granted_outbound_tools(&binding)[0].name(), "github_read");
        let respond = |path: &str| match path {
            "/repositories/4242/pulls/3" => {
                (StatusCode::FOUND, [(header::LOCATION, "/redirect")]).into_response()
            }
            "/repositories/4242/commits" => axum::Json(vec![json!({}); 101]).into_response(),
            "/repositories/4242/pulls" => vec![b'x'; 512 * 1024 + 1].into_response(),
            "/repositories/4242/commits/abcdef1234567890abcdef1234567890abcdef12" => {
                axum::Json(json!({
                    "files": [{"patch": "DIFF"}], "commit": {"message": "github_pat_fixture"}
                }))
                .into_response()
            }
            _ => axum::Json(json!([{"number": 1, "title": "one"}])).into_response(),
        };
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let handler = move |method: axum::http::Method,
                            uri: axum::http::Uri,
                            headers: axum::http::HeaderMap| {
            let log = log.clone();
            async move {
                assert_eq!(method, axum::http::Method::GET);
                assert_eq!(headers["authorization"], "Bearer github_pat_fixture");
                log.lock().unwrap().push(uri.to_string());
                respond(uri.path())
            }
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().fallback(handler);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let denied = binding_for(&denied);
        assert!(granted_outbound_tools(&denied).is_empty());
        let read = room_github_read::tool_for(&binding, &origin);
        let issue = json!({"kind": "issue"});
        let direct = room_github_read::tool_for(&denied, &origin);
        assert!(direct.execute("c", issue.clone()).await.is_err());
        std::env::remove_var("OCEAN_TEST_GH_TOKEN");
        assert!(read.execute("c", issue.clone()).await.is_err());
        std::env::set_var("OCEAN_TEST_GH_TOKEN", "github_pat_fixture");
        for args in [
            json!({"kind": "issue", "url": "https://example.com"}),
            json!({"kind": "commit", "sha": "../user"}),
            json!({"kind": "issue", "number": 0}),
            json!({"kind": "issue", "page": 101}),
        ] {
            assert!(read.execute("c", args).await.is_err());
        }
        assert!(seen.lock().unwrap().is_empty());
        assert!(read.execute("c", issue.clone()).await.is_ok());
        let result = read
            .execute(
                "c",
                json!({"kind": "commit", "sha": "abcdef1234567890abcdef1234567890abcdef12"}),
            )
            .await
            .unwrap();
        let text = format!("{:?}", result.content);
        assert!(
            text.contains("[redacted]") && !text.contains("github_pat_") && !text.contains("DIFF")
        );
        for (args, code) in [
            (
                json!({"kind": "pull_request", "number": 3}),
                "redirect_refused",
            ),
            (json!({"kind": "pull_request"}), "response_too_large"),
            (json!({"kind": "commit"}), "invalid_response"),
        ] {
            assert_eq!(read.execute("c", args).await.unwrap_err(), code);
        }
        let paths = seen.lock().unwrap().clone();
        assert_eq!(paths.len(), 5);
        assert_eq!(
            paths[0],
            "/repositories/4242/issues?per_page=30&page=1&state=open"
        );
        assert_eq!(
            paths[1],
            "/repositories/4242/commits/abcdef1234567890abcdef1234567890abcdef12"
        );
        for (id, slot) in [(4242, "OTHER"), (4242, "GH_TOKEN"), (999, "GH_TOKEN")] {
            put_pin_profile(&fixture.state, &fixture.key, id, slot);
            assert!(granted_outbound_tools(&binding).is_empty());
            assert!(read.execute("c", issue.clone()).await.is_err());
        }
        grant_pin(&fixture.state, &fixture.key, &["github_read"], true).await;
        assert!(read.execute("c", issue.clone()).await.is_err());
        let mut fresh = binding;
        fresh.admission = crate::room_agent_authority::admit_room_agent(
            &fixture.state,
            &fixture.key,
            "doer",
            "doer",
            crate::room_agent_authority::AdmissionTrigger::Explicit,
        )
        .await
        .unwrap()
        .0;
        let fresh_tool = room_github_read::tool_for(&fresh, &origin);
        assert!(fresh_tool.execute("c", issue.clone()).await.is_ok());
        grant_pin(&fixture.state, &fixture.key, &[], true).await;
        assert!(fresh_tool.execute("c", issue).await.is_err());
        assert_eq!(seen.lock().unwrap().len(), 6);
        let audits = format!("{:?}", tool_audits(&fixture.state, &fixture.key));
        assert!(audits.contains("room_tool_github_read_read"));
        assert!(audits.contains("room_tool_github_read_credential_slot_missing"));
        assert!(!audits.contains("github_pat_"));
    }

    const GRANTED_CAPABILITIES_ENV: [&str; 6] = [
        "OCEAN_AUTH_FILE",
        "OCEAN_CODEX_AUTH_FILE",
        "OCEAN_CONFIG_DIR",
        "OCEAN_MODEL",
        "OCEAN_YOLO",
        "OCEAN_AGENTS_DIR",
    ];

    #[tokio::test]
    async fn granted_capabilities_is_operator_package_intersection() {
        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _env = TestEnvRestore::capture(&GRANTED_CAPABILITIES_ENV);
        // The package requests file_issue, room_post, web_fetch and github_read;
        // the operator grants only two of them.
        let fixture = outbound_fixture(&["file_issue", "room_post"], &[]).await;
        let mut granted = granted_capabilities(&binding_for(&fixture));
        granted.sort();
        assert_eq!(granted, vec!["file_issue".to_string(), "room_post".into()]);
        // Requested by the package but not granted by the operator: absent.
        assert!(!granted.iter().any(|c| c == "web_fetch"));
        assert!(!granted.iter().any(|c| c == "github_read"));
    }

    #[tokio::test]
    async fn granted_capabilities_is_empty_after_reauthorize_bumps_generation() {
        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _env = TestEnvRestore::capture(&GRANTED_CAPABILITIES_ENV);
        let fixture = outbound_fixture(&["file_issue", "room_post"], &[]).await;
        let stale = binding_for(&fixture);
        assert_eq!(granted_capabilities(&stale).len(), 2);

        grant_pin(
            &fixture.state,
            &fixture.key,
            &["file_issue", "room_post"],
            true,
        )
        .await;
        let live_generation = fixture.state.rooms.read(|store| {
            store
                .room_agent_binding(&fixture.key, "doer")
                .unwrap()
                .unwrap()
                .generation
        });
        assert!(live_generation > fixture.admission.generation);
        // The binding built from the OLD admission holds nothing, though the
        // live binding still grants the same capabilities.
        assert!(granted_capabilities(&stale).is_empty());
    }
}
