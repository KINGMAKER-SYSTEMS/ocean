//! Rooms Phase 2 Stage 2b — the room profile routes and credential-slot status.
//!
//! See `docs/specs/2026-09-08-ocean-rooms-phase2-room-profile-and-contributed-folders-manifest.md`
//! §2.1, §6, §7.
//!
//! # What this module owns
//!
//! 1. **Validation** of a profile write: total, typed, and writes nothing on
//!    refusal. A `remote` that parses as a filesystem path, an unknown resolver
//!    scheme, a slot name that is not an identifier, a duplicate alias — each
//!    is its own 400 code so the Surface can point at the field.
//! 2. **The operator gate** on `PUT`, identical to Phase 1: header-only
//!    credential, 503 when unavailable, replay-safe `decision_id`.
//! 3. **Credential-slot resolution** ([`resolve_slots`]): walk each slot's
//!    resolvers on THIS node and report a status. The value, when one exists,
//!    is never read into this module — `env:` checks presence, `oauth:` checks
//!    that a provider block exists in the daemon's own `auth.json` and whether
//!    its `expires` is in the past. `gh:github.com` checks GitHub CLI login
//!    status by exit code. What the daemon serves is `resolved`,
//!    `missing`, `expired`, or `resolver_not_open`; never the credential.
//!
//! # Phase 2b restrictions (manifest §2.1, ruling §11.1)
//!
//! - For new decisions, every `resource_id`, `default_resource_id`, or
//!   `agent_defaults` value must name a grant in this room that is not revoked
//!   (`resource_not_found` otherwise). The store validates references in the
//!   write transaction, after resolving consumed decisions: an exact retry
//!   remains idempotent after revocation and cannot mint new authority.
//! - `keychain:` is a valid scheme that resolves to `resolver_not_open`.
//! - Tool `installed` status is REPORTED on read, not enforced on write. The
//!   write-time refusal the manifest names lands with the resource-aware tools
//!   in 2d, when there is a single inventory to check against; recorded as a
//!   deviation in the manifest.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path as FsPath;
use std::process::Stdio;
use std::time::Duration;

use axum::{
    extract::{rejection::JsonRejection, Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::Utc;
use ocean_core::{FederatedActorType, FederatedRoomRole, RoomAccessState, RoomKey};
use ocean_store::{
    CredentialSlot, PutRoomProfileInput, RepoRef, RoomProfile, RoomStoreError, ToolRef, ToolRefKind,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::AppState;
use crate::persistent_rooms::publish_room_wake;
use crate::room_agent_authority::{
    decision_digest, operator, validate_decision_id, validate_member_id, ApiError,
};

const GH_RESOLVER: &str = "gh:github.com";
const GH_STATUS_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(test)]
tokio::task_local! {
    static TEST_GH_EXECUTABLE: std::path::PathBuf;
}

const MAX_REPOS: usize = 32;
const MAX_TOOLS: usize = 32;
const MAX_SLOTS: usize = 32;
const MAX_RESOLVERS: usize = 8;
const MAX_ALLOWED_TOOLS: usize = 128;
const MAX_ALIAS_CHARS: usize = 64;
const MAX_REMOTE_CHARS: usize = 512;
const MAX_PURPOSE_CHARS: usize = 200;
const MAX_NAME_CHARS: usize = 128;
const MAX_AGENT_DEFAULTS: usize = 64;

// ── Request body ──────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PutProfileBody {
    decision_id: String,
    #[serde(default)]
    repos: Vec<RepoRefBody>,
    #[serde(default)]
    tools: Vec<ToolRefBody>,
    #[serde(default)]
    credential_slots: Vec<CredentialSlotBody>,
    #[serde(default)]
    default_resource_id: Option<String>,
    #[serde(default)]
    agent_defaults: BTreeMap<String, String>,
    #[serde(default)]
    agent_mention_convening: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RepoRefBody {
    alias: String,
    remote: String,
    #[serde(default)]
    default_branch: Option<String>,
    #[serde(default)]
    resource_id: Option<String>,
    #[serde(default)]
    github_repository_id: Option<u64>,
    #[serde(default)]
    credential_slot: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolRefBody {
    kind: String,
    name: String,
    #[serde(default)]
    allowed: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialSlotBody {
    name: String,
    #[serde(default)]
    purpose: String,
    #[serde(default)]
    required: bool,
    resolvers: Vec<String>,
}

/// The canonical content an operator approves. Hashed into `request_digest`;
/// field order is fixed by this struct so the digest is stable.
#[derive(Serialize)]
struct ProfileDecisionDigestInput<'a> {
    room_id: &'a str,
    repos: &'a [RepoRef],
    tools: &'a [ToolRef],
    credential_slots: &'a [CredentialSlot],
    default_resource_id: &'a Option<String>,
    agent_defaults: &'a BTreeMap<String, String>,
    // Preserve digests for approvals issued before this default-off policy existed.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    agent_mention_convening: bool,
}

// ── Validation ────────────────────────────────────────────────────────────────

/// A bounded, single-line, control-free string. Same character policy as
/// `ocean_core::bounded_prose`: a value that can carry a newline or a bracket
/// can forge a row in anything that renders the profile as text.
fn bounded_text(raw: &str, max_chars: usize, code: &'static str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > max_chars
        || trimmed
            .chars()
            .any(|c| c.is_control() || c == '[' || c == ']')
    {
        return Err(ApiError::bad_request(code));
    }
    Ok(trimmed.to_string())
}

/// `[A-Za-z][A-Za-z0-9_.-]*`, bounded. Aliases, tool names, slot names.
fn identifier(raw: &str, max_chars: usize, code: &'static str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    let mut chars = trimmed.chars();
    let ok_first = chars.next().is_some_and(|c| c.is_ascii_alphabetic());
    let ok_rest = chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if !ok_first || !ok_rest || trimmed.chars().count() > max_chars {
        return Err(ApiError::bad_request(code));
    }
    Ok(trimmed.to_string())
}

/// A repository remote is a URL or an scp-style `user@host:path`. It is never
/// a filesystem path: a room profile is portable intent, and a local path in
/// it would be a private fact projected as if it were shared.
fn repo_remote(raw: &str) -> Result<String, ApiError> {
    let remote = bounded_text(raw, MAX_REMOTE_CHARS, "invalid_repo_remote")?;
    if remote.chars().any(char::is_whitespace) {
        return Err(ApiError::bad_request("invalid_repo_remote"));
    }
    let looks_like_path = remote.starts_with('/')
        || remote.starts_with('.')
        || remote.starts_with('~')
        || remote.starts_with("file:");
    if looks_like_path {
        return Err(ApiError::bad_request("invalid_repo_remote"));
    }
    let has_url_scheme = remote.split_once("://").is_some_and(|(scheme, rest)| {
        matches!(scheme, "https" | "http" | "ssh" | "git") && !rest.is_empty()
    });
    // scp-style: `git@github.com:org/repo.git` — an `@`, then a host, then a
    // `:` that is NOT introducing a port-looking or URL-looking remainder.
    let scp_style = remote
        .split_once('@')
        .and_then(|(user, rest)| rest.split_once(':').map(|(host, path)| (user, host, path)))
        .is_some_and(|(user, host, path)| {
            !user.is_empty() && !host.is_empty() && !path.is_empty() && !host.contains('/')
        });
    if !has_url_scheme && !scp_style {
        return Err(ApiError::bad_request("invalid_repo_remote"));
    }
    Ok(remote)
}

/// Validate the resolver grammar. GitHub CLI supports only `gh:github.com`.
fn resolver(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim();
    let Some((scheme, target)) = trimmed.split_once(':') else {
        return Err(ApiError::bad_request("invalid_resolver"));
    };
    let ok = match scheme {
        "oauth" => {
            !target.is_empty()
                && target.len() <= 64
                && target
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        }
        "env" => {
            !target.is_empty()
                && target.len() <= 128
                && target
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && target
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        "gh" => trimmed == GH_RESOLVER,
        "keychain" => target.split_once('/').is_some_and(|(service, account)| {
            !service.is_empty()
                && !account.is_empty()
                && target.len() <= 200
                && !target.chars().any(|c| c.is_control() || c.is_whitespace())
        }),
        _ => false,
    };
    if !ok {
        return Err(ApiError::bad_request("invalid_resolver"));
    }
    Ok(trimmed.to_string())
}

struct ValidatedProfile {
    repos: Vec<RepoRef>,
    tools: Vec<ToolRef>,
    credential_slots: Vec<CredentialSlot>,
    default_resource_id: Option<String>,
    agent_defaults: BTreeMap<String, String>,
    agent_mention_convening: bool,
}

fn validate(body: PutProfileBody) -> Result<(String, ValidatedProfile), ApiError> {
    let decision_id = validate_decision_id(&body.decision_id)?;

    // Resource references are shape-checked here and checked against grants by
    // the store write transaction after replay resolution — validation stays pure.
    let default_resource_id = body
        .default_resource_id
        .as_deref()
        .map(|id| identifier(id, MAX_NAME_CHARS, "invalid_resource_id"))
        .transpose()?;
    let mut agent_defaults = BTreeMap::new();
    for (agent, resource_id) in &body.agent_defaults {
        let agent = validate_member_id(agent, "invalid_agent_member_id")?;
        if agent.is_empty() {
            return Err(ApiError::bad_request("invalid_agent_member_id"));
        }
        let resource_id = identifier(resource_id, MAX_NAME_CHARS, "invalid_resource_id")?;
        agent_defaults.insert(agent, resource_id);
    }
    if agent_defaults.len() > MAX_AGENT_DEFAULTS {
        return Err(ApiError::bad_request("profile_too_large"));
    }

    if body.repos.len() > MAX_REPOS
        || body.tools.len() > MAX_TOOLS
        || body.credential_slots.len() > MAX_SLOTS
    {
        return Err(ApiError::bad_request("profile_too_large"));
    }

    let mut aliases = BTreeSet::new();
    let mut repos = Vec::with_capacity(body.repos.len());
    for repo in body.repos {
        let alias = identifier(&repo.alias, MAX_ALIAS_CHARS, "invalid_repo_alias")?;
        if !aliases.insert(alias.clone()) {
            return Err(ApiError::bad_request("duplicate_repo_alias"));
        }
        let remote = repo_remote(&repo.remote)?;
        let default_branch = repo
            .default_branch
            .as_deref()
            .map(|b| bounded_text(b, MAX_NAME_CHARS, "invalid_default_branch"))
            .transpose()?;
        let resource_id = repo
            .resource_id
            .as_deref()
            .map(|id| identifier(id, MAX_NAME_CHARS, "invalid_resource_id"))
            .transpose()?;
        repos.push(RepoRef {
            alias,
            remote,
            default_branch,
            resource_id,
            github_repository_id: repo.github_repository_id,
            credential_slot: repo
                .credential_slot
                .as_deref()
                .map(|s| identifier(s, 64, "invalid_credential_slot_name"))
                .transpose()?,
        });
    }

    let mut tool_keys = BTreeSet::new();
    let mut tools = Vec::with_capacity(body.tools.len());
    for tool in body.tools {
        let kind = ToolRefKind::parse(tool.kind.trim())
            .ok_or_else(|| ApiError::bad_request("invalid_tool_kind"))?;
        let name = identifier(&tool.name, MAX_NAME_CHARS, "invalid_tool_name")?;
        if !tool_keys.insert((kind.as_str(), name.clone())) {
            return Err(ApiError::bad_request("duplicate_tool"));
        }
        if tool.allowed.len() > MAX_ALLOWED_TOOLS {
            return Err(ApiError::bad_request("profile_too_large"));
        }
        let mut allowed = tool
            .allowed
            .iter()
            .map(|a| identifier(a, MAX_NAME_CHARS, "invalid_tool_name"))
            .collect::<Result<Vec<_>, _>>()?;
        allowed.sort();
        allowed.dedup();
        tools.push(ToolRef {
            kind,
            name,
            allowed,
        });
    }

    let mut slot_names = BTreeSet::new();
    let mut credential_slots = Vec::with_capacity(body.credential_slots.len());
    for slot in body.credential_slots {
        let name = slot.name.trim();
        let ok_name = name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
            && name
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            && name.len() <= 64;
        if !ok_name {
            return Err(ApiError::bad_request("invalid_credential_slot_name"));
        }
        if !slot_names.insert(name.to_string()) {
            return Err(ApiError::bad_request("duplicate_credential_slot"));
        }
        let purpose = if slot.purpose.trim().is_empty() {
            String::new()
        } else {
            bounded_text(
                &slot.purpose,
                MAX_PURPOSE_CHARS,
                "invalid_credential_slot_purpose",
            )?
        };
        if slot.resolvers.is_empty() || slot.resolvers.len() > MAX_RESOLVERS {
            return Err(ApiError::bad_request("invalid_resolver"));
        }
        let resolvers = slot
            .resolvers
            .iter()
            .map(|r| resolver(r))
            .collect::<Result<Vec<_>, _>>()?;
        credential_slots.push(CredentialSlot {
            name: name.to_string(),
            purpose,
            required: slot.required,
            resolvers,
        });
    }

    let mut has_pin = false;
    for repo in &repos {
        match (repo.github_repository_id, repo.credential_slot.as_ref()) {
            (None, None) => {}
            (Some(id), Some(slot)) if id > 0 && slot_names.contains(slot) => {
                if has_pin {
                    return Err(ApiError::bad_request("duplicate_github_repository_pin"));
                }
                has_pin = true;
            }
            (Some(_), Some(_)) => {
                return Err(ApiError::bad_request("invalid_github_repository_pin"))
            }
            _ => return Err(ApiError::bad_request("invalid_github_repository_pin")),
        }
        if repo.github_repository_id.is_some()
            && crate::github::validate_github_remote(&repo.remote).is_err()
        {
            return Err(ApiError::bad_request("invalid_github_repository_pin"));
        }
    }

    Ok((
        decision_id,
        ValidatedProfile {
            repos,
            tools,
            credential_slots,
            default_resource_id,
            agent_defaults,
            agent_mention_convening: body.agent_mention_convening,
        },
    ))
}

// ── Credential-slot resolution ────────────────────────────────────────────────

/// A slot's status on THIS node. Never carries a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct SlotStatus {
    pub(super) name: String,
    pub(super) required: bool,
    /// `resolved` | `missing` | `expired` | `resolver_not_open`
    pub(super) status: &'static str,
    /// The resolver that satisfied the slot, when `resolved`. Internal
    /// only: the manifest pins `credential_slots[]` to exactly
    /// `{name, required, status}` — never serialized, so no resolver,
    /// provider, or environment-variable metadata reaches a client.
    #[serde(skip)]
    pub(super) resolver: Option<String>,
}

impl SlotStatus {
    pub(super) fn blocks_admission(&self) -> bool {
        self.required && self.status != "resolved"
    }
}

/// What one resolver found. Ordered so the worst of several can be picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Probe {
    Missing,
    NotOpen,
    Expired,
    Resolved,
}

/// The one field this module may consult from an `auth.json` block. Every
/// other field (access/refresh tokens, account ids) is skipped by the
/// deserializer's unknown-field path — its value is never materialized as a
/// String in this process, honoring the module's least-privilege claim.
#[derive(serde::Deserialize)]
struct AuthBlockWire {
    #[serde(default)]
    expires: Option<i64>,
}

/// A top-level value that is not an object (the file allows free-form keys)
/// contributes no expiry; `IgnoredAny` keeps its contents unmaterialized.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum AuthBlockEntry {
    Block(AuthBlockWire),
    Other(serde::de::IgnoredAny),
}

/// The daemon's own `auth.json`: only the top-level provider keys and each
/// block's `expires` are consulted; credential values are skipped by the
/// deserializer rather than parsed and dropped.
fn auth_blocks(config_dir: &FsPath) -> BTreeMap<String, Option<i64>> {
    let path = config_dir.join("auth.json");
    let Ok(raw) = std::fs::read(&path) else {
        return BTreeMap::new();
    };
    let Ok(root) = serde_json::from_slice::<BTreeMap<String, AuthBlockEntry>>(&raw) else {
        return BTreeMap::new();
    };
    root.into_iter()
        .filter_map(|(key, entry)| match entry {
            AuthBlockEntry::Block(block) => Some((key, block.expires)),
            // A non-object value is not a credential block: absent, not
            // present-without-expiry, exactly as the opaque-read behaved.
            AuthBlockEntry::Other(_) => None,
        })
        .collect()
}

async fn probe_gh_login() -> Probe {
    #[cfg(test)]
    let executable = TEST_GH_EXECUTABLE.try_with(Clone::clone).ok();
    #[cfg(test)]
    let mut command =
        tokio::process::Command::new(executable.as_deref().unwrap_or(FsPath::new("gh")));
    #[cfg(not(test))]
    let mut command = tokio::process::Command::new("gh");

    command
        .args(["auth", "status", "--hostname", "github.com"])
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_DEBUG")
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    match tokio::time::timeout(GH_STATUS_TIMEOUT, command.status()).await {
        Ok(Ok(status)) if status.success() => Probe::Resolved,
        _ => Probe::Missing,
    }
}

fn probe(resolver: &str, auth: &BTreeMap<String, Option<i64>>, now_secs: i64) -> Probe {
    let Some((scheme, target)) = resolver.split_once(':') else {
        return Probe::Missing;
    };
    match scheme {
        "env" => match std::env::var_os(target) {
            Some(v) if !v.is_empty() => Probe::Resolved,
            _ => Probe::Missing,
        },
        "oauth" => match auth.get(target) {
            None => Probe::Missing,
            Some(None) => Probe::Resolved,
            Some(Some(expires)) => {
                // `oauth_refresh.rs` stores ms; older blocks stored seconds.
                let expires_secs = if *expires >= 1_000_000_000_000 {
                    expires / 1_000
                } else {
                    *expires
                };
                if expires_secs > now_secs {
                    Probe::Resolved
                } else {
                    Probe::Expired
                }
            }
        },
        "keychain" => Probe::NotOpen,
        _ => Probe::Missing,
    }
}

/// Resolve every slot's status on this node. The first resolver that resolves
/// wins; otherwise the slot reports the most informative failure it saw
/// (`expired` over `resolver_not_open` over `missing`), so an operator learns
/// "your token lapsed" before "keychain isn't wired yet".
async fn resolve_slots(slots: &[CredentialSlot], config_dir: &FsPath) -> Vec<SlotStatus> {
    let auth = auth_blocks(config_dir);
    let now_secs = Utc::now().timestamp();
    let gh_login = tokio::sync::OnceCell::new();
    let mut statuses = Vec::with_capacity(slots.len());
    for slot in slots {
        let mut worst = Probe::Missing;
        let mut resolved_by = None;
        for resolver in &slot.resolvers {
            let result = if resolver == GH_RESOLVER {
                *gh_login.get_or_init(probe_gh_login).await
            } else {
                probe(resolver, &auth, now_secs)
            };
            match result {
                Probe::Resolved => {
                    resolved_by = Some(resolver.clone());
                    break;
                }
                other => worst = worst.max(other),
            }
        }
        let status = match (resolved_by.is_some(), worst) {
            (true, _) => "resolved",
            (false, Probe::Expired) => "expired",
            (false, Probe::NotOpen) => "resolver_not_open",
            (false, _) => "missing",
        };
        statuses.push(SlotStatus {
            name: slot.name.clone(),
            required: slot.required,
            status,
            resolver: resolved_by,
        });
    }
    statuses
}

#[derive(Serialize)]
pub(super) struct GithubPin {
    pub repository_id: u64,
    pub slot: String,
    pub revision: u64,
}

pub(super) fn github_pin(profile: &RoomProfile) -> Option<GithubPin> {
    profile.repos.iter().find_map(|repo| {
        Some(GithubPin {
            repository_id: repo.github_repository_id.filter(|id| *id > 0)?,
            slot: repo.credential_slot.clone()?,
            revision: profile.revision,
        })
    })
}

/// The owner provisions a repository-scoped, read-only fine-grained PAT in
/// the declared environment slot. Never borrow an interactive login.
pub(super) fn resolve_slot_token(
    profile: &RoomProfile,
    name: &str,
) -> Result<String, &'static str> {
    let slot = profile
        .credential_slots
        .iter()
        .find(|s| s.name == name)
        .ok_or("credential_slot_missing")?;
    let token = slot
        .resolvers
        .iter()
        .filter_map(|resolver| std::env::var(resolver.strip_prefix("env:")?).ok())
        .find(|token| {
            token.starts_with("github_pat_")
                && token.len() <= 512
                && token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        });
    token.ok_or(if slot.resolvers.iter().any(|r| !r.starts_with("env:")) {
        "resolver_not_open"
    } else {
        "credential_slot_missing"
    })
}

// ── Projection ────────────────────────────────────────────────────────────────

pub(super) fn profile_projection(profile: &RoomProfile) -> Value {
    let credential_slots = if profile
        .repos
        .iter()
        .any(|repo| repo.github_repository_id.is_some())
    {
        json!(profile
            .credential_slots
            .iter()
            .map(|slot| json!({
                "name": slot.name,
                "purpose": slot.purpose,
                "required": slot.required,
            }))
            .collect::<Vec<_>>())
    } else {
        json!(profile.credential_slots)
    };
    json!({
        "room_id": profile.room_id,
        "revision": profile.revision.to_string(),
        "repos": profile.repos.iter().map(|repo| {
            if repo.github_repository_id.is_some() {
                json!({
                    "alias": repo.alias,
                    "remote": repo.remote,
                    "default_branch": repo.default_branch,
                    "resource_id": repo.resource_id,
                    "github_repository_id": repo.github_repository_id,
                    "credential_slot": repo.credential_slot,
                })
            } else {
                json!(repo)
            }
        }).collect::<Vec<_>>(),
        "tools": profile.tools.iter().map(|t| json!({
            "kind": t.kind.as_str(),
            "name": t.name,
            "allowed": t.allowed,
            // Reported, not enforced, in 2b (see module docs).
            "installed": "unknown",
        })).collect::<Vec<_>>(),
        "credential_slots": credential_slots,
        "default_resource_id": profile.default_resource_id,
        "agent_defaults": profile.agent_defaults,
        "agent_mention_convening": profile.agent_mention_convening,
        "updated_by": profile.updated_by,
        "updated_at": profile.updated_at,
        "decision_id": profile.decision_id,
    })
}

/// The `{profile, credential_slots}` pair every profile-bearing response
/// carries, so `GET`, `PUT`, and `inspect` cannot disagree on shape.
async fn profile_with_slots(state: &AppState, profile: Option<&RoomProfile>) -> (Value, Value) {
    match profile {
        Some(profile) => {
            let slots = resolve_slots(&profile.credential_slots, state.runtime.config_dir()).await;
            (profile_projection(profile), json!(slots))
        }
        None => (Value::Null, json!([])),
    }
}

// ── Routes ────────────────────────────────────────────────────────────────────

pub(super) async fn room_profile_get(
    State(state): State<AppState>,
    Path(key): Path<String>,
) -> (StatusCode, Json<Value>) {
    let room = RoomKey::new(key.trim());
    if room.as_str().is_empty() {
        return ApiError::bad_request("invalid_room_key").response();
    }
    match state.rooms.read(|store| store.room_profile(&room)) {
        Ok(profile) => {
            let (profile, slots) = profile_with_slots(&state, profile.as_ref()).await;
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "profile": profile, "credential_slots": slots })),
            )
        }
        Err(error) => ApiError::from(error).response(),
    }
}

pub(super) async fn room_profile_put(
    State(state): State<AppState>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Result<Json<PutProfileBody>, JsonRejection>,
) -> (StatusCode, Json<Value>) {
    let result = async {
        let principal = operator(&state, &headers)?;
        let Json(body) = body.map_err(|_| ApiError::bad_request("invalid_request"))?;
        let room = RoomKey::new(key.trim());
        if room.as_str().is_empty() {
            return Err(ApiError::bad_request("invalid_room_key"));
        }
        let (decision_id, validated) = validate(body)?;
        let digest = decision_digest(&ProfileDecisionDigestInput {
            room_id: room.as_str(),
            repos: &validated.repos,
            tools: &validated.tools,
            credential_slots: &validated.credential_slots,
            default_resource_id: &validated.default_resource_id,
            agent_defaults: &validated.agent_defaults,
            agent_mention_convening: validated.agent_mention_convening,
        })?;
        let created_before = state
            .rooms
            .read(|store| store.room_profile(&room))
            .map_err(ApiError::from)?
            .is_none();
        let local_human = crate::persistent_rooms::daemon_owner(&state).map_err(ApiError::from)?;
        let (profile, changed, audit) = state.rooms.write(|store| -> Result<_, ApiError> {
            let current = store.room_profile(&room).map_err(ApiError::from)?;
            // Fresh pin creation, retention, replacement AND removal require
            // the room owner, not merely this node's operator credential.
            let owner_required = validated.agent_mention_convening
                || validated
                    .repos
                    .iter()
                    .any(|repo| repo.github_repository_id.is_some())
                || current.as_ref().is_some_and(|profile| {
                    profile.agent_mention_convening
                        || profile
                            .repos
                            .iter()
                            .any(|repo| repo.github_repository_id.is_some())
                });
            if owner_required
                && store
                    .room_profile_decision(&room, &decision_id)
                    .map_err(ApiError::from)?
                    .is_none()
            {
                let access = store.room_access(&room).map_err(ApiError::from)?;
                let is_owner = if access.state == RoomAccessState::Local {
                    store
                        .local_room_owner(&room)
                        .map_err(ApiError::from)?
                        .is_some_and(|owner| {
                            owner.eligible && owner.member_id == local_human.participant_id
                        })
                } else {
                    let credential = store.room_credential(&room).map_err(ApiError::from)?;
                    matches!(
                        access.state,
                        RoomAccessState::Live | RoomAccessState::Recovering
                    ) && credential.is_some_and(|credential| {
                        access.members.iter().any(|member| {
                            member.member_id == credential.local_human_member_id
                                && member.actor_type == FederatedActorType::User
                                && member.role_in_room == FederatedRoomRole::Owner
                        })
                    })
                };
                if !is_owner {
                    return Err(ApiError::forbidden("room_owner_required"));
                }
            }
            store
                .put_room_profile(
                    &room,
                    PutRoomProfileInput {
                        repos: validated.repos,
                        tools: validated.tools,
                        credential_slots: validated.credential_slots,
                        default_resource_id: validated.default_resource_id,
                        agent_defaults: validated.agent_defaults,
                        agent_mention_convening: validated.agent_mention_convening,
                        updated_by: principal.id().to_string(),
                        decision_id,
                        request_digest: digest,
                    },
                    Utc::now(),
                )
                .map_err(|error| match error {
                    // Keep the profile route's typed refusal while the store owns
                    // replay, grant validation and the write in one transaction.
                    RoomStoreError::UnknownResourceGrant { .. } => {
                        ApiError::bad_request("resource_not_found")
                    }
                    other => ApiError::from(other),
                })
        })?;
        if let Some(audit) = audit.as_ref() {
            publish_room_wake(&state, &room, audit);
        }
        let (projection, slots) = profile_with_slots(&state, Some(&profile)).await;
        Ok((
            if created_before && changed {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            },
            json!({
                "ok": true,
                "changed": changed,
                "profile": projection,
                "credential_slots": slots,
            }),
        ))
    }
    .await;
    match result {
        Ok((status, body)) => (status, Json(body)),
        Err(error) => error.response(),
    }
}

/// Admission-time check (manifest §6): a required slot that does not resolve
/// on this node refuses the turn. Returns the first blocking slot's name so
/// the audit can say WHICH slot, never what it would have held.
pub(super) async fn blocking_slot(
    state: &AppState,
    room: &RoomKey,
) -> Result<Option<String>, RoomStoreError> {
    let Some(profile) = state.rooms.read(|store| store.room_profile(room))? else {
        return Ok(None);
    };
    Ok(
        resolve_slots(&profile.credential_slots, state.runtime.config_dir())
            .await
            .into_iter()
            .find(SlotStatus::blocks_admission)
            .map(|slot| slot.name),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn put_profile_route(
        app: axum::Router,
        room: &RoomKey,
        body: Value,
    ) -> (StatusCode, Value) {
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let response = app
            .oneshot(
                axum::http::Request::put(format!("/v1/rooms/persistent/{room}/profile"))
                    .header("content-type", "application/json")
                    .header("x-ocean-operator", "test-room-operator")
                    .body(axum::body::Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    fn pinned_profile_body() -> Value {
        json!({
            "decision_id": uuid::Uuid::new_v4().to_string(),
            "repos": [{
                "alias": "source", "remote": "git@github.com:example/app.git",
                "github_repository_id": 12345, "credential_slot": "GITHUB",
            }],
            "credential_slots": [{
                "name": "GITHUB", "purpose": "Repository access", "required": true,
                "resolvers": ["env:OCEAN_PROFILE_PIN_FIXTURE_TOKEN", "keychain:pin-service/pin-account"],
            }],
        })
    }

    #[tokio::test]
    async fn github_pin_requires_owner_and_round_trips_without_resolver_disclosure() {
        use crate::tests::{isolated_room_fixture_state, TestEnvRestore, AUTO_CONVENE_ENV_LOCK};
        use http_body_util::BodyExt;
        use ocean_store::{RoomStore, SqliteRoomStore};
        use tower::ServiceExt;

        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&[
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
            "OCEAN_PROFILE_PIN_FIXTURE_TOKEN",
        ]);
        std::env::set_var("OCEAN_PROFILE_PIN_FIXTURE_TOKEN", "pin-fixture-secret");
        let tmp = tempfile::tempdir().unwrap();
        let state = isolated_room_fixture_state(&tmp);
        let path = tmp.path().join("pin-rooms.db");
        let room = RoomKey::new("github-pin");
        let mut access: ocean_core::RoomAccessProjection = serde_json::from_value(json!({
            "state": "live", "members": [{
                "member_id": "invited", "actor_type": "user", "role_in_room": "member",
                "display_name": "Invited", "joined_at": Utc::now().to_rfc3339(),
            }], "outbox": [],
        }))
        .unwrap();
        state.rooms.write(|store| {
            *store = SqliteRoomStore::open(&path).unwrap();
            store.create(room.clone(), "Pin", None, Utc::now()).unwrap();
            store
                .install_room_credential(&room, "fixture-bearer", "invited")
                .unwrap();
            store.replace_room_access(&room, &access).unwrap();
        });
        let app = crate::room_routes().with_state(state.clone());
        let body = pinned_profile_body();
        // A valid node operator who is only a room member cannot create a pin.
        let (status, rejected) = put_profile_route(app.clone(), &room, body.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(rejected["error"], "room_owner_required");
        state.rooms.read(|store| {
            assert!(store.room_profile(&room).unwrap().is_none());
            assert!(store
                .room_profile_decision(&room, body["decision_id"].as_str().unwrap())
                .unwrap()
                .is_none());
        });
        access.members[0].role_in_room = FederatedRoomRole::Owner;
        state
            .rooms
            .write(|store| store.replace_room_access(&room, &access))
            .unwrap();
        let (status, created) = put_profile_route(app.clone(), &room, body.clone()).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert_eq!(
            created["profile"]["repos"][0]["github_repository_id"],
            12345
        );
        assert_eq!(created["profile"]["repos"][0]["credential_slot"], "GITHUB");
        assert_eq!(created["profile"]["agent_mention_convening"], false);
        assert_eq!(
            created["profile"]["credential_slots"],
            json!([{
                "name": "GITHUB", "purpose": "Repository access", "required": true,
            }])
        );
        assert_eq!(
            created["credential_slots"],
            json!([{
                "name": "GITHUB", "required": true, "status": "resolved",
            }])
        );
        state.rooms.write(|store| {
            *store = SqliteRoomStore::open(&path).unwrap();
            let stored = store.room_profile(&room).unwrap().unwrap();
            assert_eq!(stored.repos[0].github_repository_id, Some(12345));
            assert_eq!(stored.repos[0].credential_slot.as_deref(), Some("GITHUB"));
            assert_eq!(stored.credential_slots[0].resolvers.len(), 2);
        });
        let response = app
            .clone()
            .oneshot(
                axum::http::Request::get(format!("/v1/rooms/persistent/{room}/profile"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let fetched: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(fetched["profile"], created["profile"]);
        let transcript = state
            .rooms
            .read(|store| store.transcript(&room, None))
            .unwrap();
        // Check entire GET/PUT bodies and audit, not only the repo or statuses.
        for serialized in [
            created.to_string(),
            fetched.to_string(),
            serde_json::to_string(&transcript).unwrap(),
        ] {
            for forbidden in [
                "resolvers",
                "OCEAN_PROFILE_PIN_FIXTURE_TOKEN",
                "pin-service",
                "pin-account",
                "pin-fixture-secret",
            ] {
                assert!(!serialized.contains(forbidden), "disclosed {forbidden}");
            }
        }

        // Rejections must not consume a decision, revise the profile or audit.
        for (field, value, error) in [
            (
                "github_repository_id",
                Value::Null,
                "invalid_github_repository_pin",
            ),
            (
                "credential_slot",
                Value::Null,
                "invalid_github_repository_pin",
            ),
            (
                "github_repository_id",
                json!(0),
                "invalid_github_repository_pin",
            ),
            ("github_repository_id", json!(-1), "invalid_request"),
            ("github_repository_id", json!(1.5), "invalid_request"),
            ("github_repository_id", json!("12345"), "invalid_request"),
            (
                "credential_slot",
                json!("UNKNOWN"),
                "invalid_github_repository_pin",
            ),
            (
                "remote",
                json!("https://gitlab.com/example/app"),
                "invalid_github_repository_pin",
            ),
            (
                "remote",
                json!("https://github.com.evil.test/example/app"),
                "invalid_github_repository_pin",
            ),
        ] {
            let mut invalid = pinned_profile_body();
            invalid["repos"][0][field] = value;
            let decision = invalid["decision_id"].as_str().unwrap().to_string();
            let (status, rejected) = put_profile_route(app.clone(), &room, invalid).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{field}: {rejected}");
            assert_eq!(rejected["error"], error);
            assert!(state
                .rooms
                .read(|store| store.room_profile_decision(&room, &decision))
                .unwrap()
                .is_none());
        }
        for duplicate in [false, true] {
            let mut invalid = pinned_profile_body();
            if duplicate {
                let mut second = invalid["repos"][0].clone();
                second["alias"] = json!("second");
                invalid["repos"].as_array_mut().unwrap().push(second);
            } else {
                invalid["credential_slots"] = json!([]);
            }
            let decision = invalid["decision_id"].as_str().unwrap().to_string();
            let (status, rejected) = put_profile_route(app.clone(), &room, invalid).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(
                rejected["error"],
                if duplicate {
                    "duplicate_github_repository_pin"
                } else {
                    "invalid_github_repository_pin"
                }
            );
            assert!(state
                .rooms
                .read(|store| store.room_profile_decision(&room, &decision))
                .unwrap()
                .is_none());
        }
        access.members[0].role_in_room = FederatedRoomRole::Member;
        state
            .rooms
            .write(|store| store.replace_room_access(&room, &access))
            .unwrap();
        // Retain, replace and remove by omission all need a fresh owner decision.
        for id in [Some(12345), Some(54321), None] {
            let mut fresh = pinned_profile_body();
            if let Some(id) = id {
                fresh["repos"][0]["github_repository_id"] = json!(id);
            } else {
                fresh["repos"] = json!([]);
            }
            let decision = fresh["decision_id"].as_str().unwrap().to_string();
            let (status, rejected) = put_profile_route(app.clone(), &room, fresh).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert_eq!(rejected["error"], "room_owner_required");
            assert!(state
                .rooms
                .read(|store| store.room_profile_decision(&room, &decision))
                .unwrap()
                .is_none());
        }
        // Consumed decisions still resolve replay before mutable owner checks.
        let (status, replay) = put_profile_route(app.clone(), &room, body.clone()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(replay["changed"], false);
        let mut mismatch = body;
        mismatch["repos"][0]["github_repository_id"] = json!(54321);
        let (status, _) = put_profile_route(app.clone(), &room, mismatch).await;
        assert_eq!(status, StatusCode::CONFLICT);
        state.rooms.read(|store| {
            assert_eq!(
                profile_projection(&store.room_profile(&room).unwrap().unwrap()),
                created["profile"]
            );
            assert_eq!(store.transcript(&room, None).unwrap(), transcript);
        });
        access.members[0].role_in_room = FederatedRoomRole::Owner;
        state
            .rooms
            .write(|store| store.replace_room_access(&room, &access))
            .unwrap();
        let mut replacement = pinned_profile_body();
        replacement["repos"][0]["github_repository_id"] = json!(54321);
        let (status, replaced) = put_profile_route(app.clone(), &room, replacement).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            replaced["profile"]["repos"][0]["github_repository_id"],
            54321
        );
        let (status, removed) = put_profile_route(
            app,
            &room,
            json!({
                "decision_id": uuid::Uuid::new_v4().to_string(),
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(removed["profile"]["repos"], json!([]));
    }

    #[tokio::test]
    async fn agent_mention_convening_is_operator_only_and_decision_bound() {
        use crate::tests::{isolated_room_fixture_state, TestEnvRestore, AUTO_CONVENE_ENV_LOCK};
        use http_body_util::BodyExt;
        use ocean_store::RoomStore;
        use tower::ServiceExt;

        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&[
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
        ]);
        let tmp = tempfile::tempdir().unwrap();
        let state = isolated_room_fixture_state(&tmp);
        let room = RoomKey::new("convening-policy");
        state
            .rooms
            .write(|store| store.create(room.clone(), "Policy", None, Utc::now()))
            .unwrap();
        let app = crate::room_routes().with_state(state.clone());
        let decision = uuid::Uuid::new_v4().to_string();
        // Base serializer's digest: no policy field, including when false.
        state
            .rooms
            .write(|store| {
                store.put_room_profile(
                &room,
                PutRoomProfileInput {
                    repos: vec![],
                    tools: vec![],
                    credential_slots: vec![],
                    default_resource_id: None,
                    agent_defaults: BTreeMap::new(),
                    agent_mention_convening: false,
                    updated_by: "legacy-operator".into(),
                    decision_id: decision.clone(),
                    request_digest:
                        "sha256:a28d72835bf6b0d9a2862a3e465c2645a952120778b37b3a7ef517a7dc68510e"
                            .into(),
                },
                Utc::now(),
            )
            })
            .unwrap();
        let (status, default) =
            put_profile_route(app.clone(), &room, json!({"decision_id": decision})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(default["changed"], false);
        assert_eq!(default["profile"]["agent_mention_convening"], false);
        // Explicit false is the same approval as legacy omission.
        let (status, replay) = put_profile_route(
            app.clone(),
            &room,
            json!({
                "decision_id": decision, "agent_mention_convening": false,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(replay["changed"], false);
        let (status, _) = put_profile_route(
            app.clone(),
            &room,
            json!({
                "decision_id": decision, "agent_mention_convening": true,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        // Neither claimed owner identity nor a query credential can replace
        // the operator header. Cookie/foreign-origin requests remain forbidden.
        for (headers, expected) in [
            (vec![], StatusCode::SERVICE_UNAVAILABLE),
            (vec![("x-ocean-operator", "john")], StatusCode::FORBIDDEN),
            (
                vec![
                    ("x-ocean-operator", "test-room-operator"),
                    ("cookie", "owner=john"),
                ],
                StatusCode::FORBIDDEN,
            ),
            (
                vec![
                    ("x-ocean-operator", "test-room-operator"),
                    ("origin", "https://untrusted.invalid"),
                ],
                StatusCode::FORBIDDEN,
            ),
        ] {
            let refused_decision = uuid::Uuid::new_v4().to_string();
            let mut request = axum::http::Request::put(format!(
                "/v1/rooms/persistent/{room}/profile?operator=test-room-operator"
            ))
            .header("content-type", "application/json");
            for (name, value) in headers {
                request = request.header(name, value);
            }
            let response = app
                .clone()
                .oneshot(
                    request
                        .body(axum::body::Body::from(
                            json!({
                                "decision_id": refused_decision, "agent_mention_convening": true,
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
            state.rooms.read(|store| {
                assert!(!store.room_agent_mention_convening(&room).unwrap());
                assert!(store
                    .room_profile_decision(&room, &refused_decision)
                    .unwrap()
                    .is_none());
                assert_eq!(store.room_profile(&room).unwrap().unwrap().revision, 1);
            });
        }
        // A valid node operator credential is not shared-room administration.
        let mut access: ocean_core::RoomAccessProjection = serde_json::from_value(json!({
            "state": "live", "members": [{
                "member_id": "invited", "actor_type": "user", "role_in_room": "member",
                "display_name": "Invited", "joined_at": Utc::now().to_rfc3339(),
            }], "outbox": [],
        }))
        .unwrap();
        state.rooms.write(|store| {
            store
                .install_room_credential(&room, "test-bearer", "invited")
                .unwrap();
            store.replace_room_access(&room, &access).unwrap();
        });
        let refused = uuid::Uuid::new_v4().to_string();
        let before = state.rooms.read(|store| store.room_profile(&room)).unwrap();
        let transcript = state
            .rooms
            .read(|store| store.transcript(&room, None))
            .unwrap();
        let (status, _) = put_profile_route(
            app.clone(),
            &room,
            json!({
                "decision_id": refused, "agent_mention_convening": true,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        state.rooms.read(|store| {
            assert_eq!(store.room_profile(&room).unwrap(), before);
            assert_eq!(store.transcript(&room, None).unwrap(), transcript);
            assert!(store
                .room_profile_decision(&room, &refused)
                .unwrap()
                .is_none());
        });
        access.members[0].role_in_room = FederatedRoomRole::Owner;
        state
            .rooms
            .write(|store| store.replace_room_access(&room, &access))
            .unwrap();
        let (status, enabled) = put_profile_route(
            app.clone(),
            &room,
            json!({
                "decision_id": uuid::Uuid::new_v4().to_string(), "agent_mention_convening": true,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(enabled["profile"]["agent_mention_convening"], true);
        access.members[0].role_in_room = FederatedRoomRole::Member;
        state
            .rooms
            .write(|store| store.replace_room_access(&room, &access))
            .unwrap();
        for policy in [false, true] {
            let refused = uuid::Uuid::new_v4().to_string();
            let (status, _) = put_profile_route(
                app.clone(),
                &room,
                json!({
                    "decision_id": refused, "agent_mention_convening": policy,
                }),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert!(state
                .rooms
                .read(|store| store.room_profile_decision(&room, &refused))
                .unwrap()
                .is_none());
        }
        let response = app
            .oneshot(
                axum::http::Request::get(format!("/v1/rooms/persistent/{room}/profile"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let fetched: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(fetched["profile"]["agent_mention_convening"], true);
        state
            .rooms
            .read(|store| assert!(store.room_agent_mention_convening(&room).unwrap()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn profile_route_reports_stored_gh_login_without_tokens() {
        use crate::tests::{isolated_room_fixture_state, TestEnvRestore, AUTO_CONVENE_ENV_LOCK};
        use http_body_util::BodyExt;
        use ocean_store::RoomStore;
        use std::os::unix::fs::PermissionsExt;
        use tower::ServiceExt;

        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&[
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
            "GH_TOKEN",
        ]);
        std::env::remove_var("GH_TOKEN");
        let tmp = tempfile::tempdir().unwrap();
        let state = isolated_room_fixture_state(&tmp);
        let room = RoomKey::new("rt-hq");
        state.rooms.write(|store| {
            store
                .create(room.clone(), "GitHub login", None, Utc::now())
                .unwrap();
        });

        let gh = tmp.path().join("gh");
        std::fs::write(
            &gh,
            r#"#!/bin/sh
[ "$*" = 'auth status --hostname github.com' ] || exit 1
[ -z "${GH_TOKEN+x}${GITHUB_TOKEN+x}${GH_DEBUG+x}" ] || exit 1
[ "$GH_PROMPT_DISABLED" = '1' ] || exit 1
printf '%s' fixture-secret
printf '%s' fixture-secret >&2
[ -f "$0.logged-in" ]
"#,
        )
        .unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
        let login = tmp.path().join("gh.logged-in");
        std::fs::write(&login, "").unwrap();

        TEST_GH_EXECUTABLE
            .scope(gh, async {
                let app = crate::room_routes().with_state(state.clone());
                let (status, created) = put_profile_route(
                    app.clone(),
                    &room,
                    json!({
                        "decision_id": uuid::Uuid::new_v4().to_string(),
                        "credential_slots": [{
                            "name": "GH_TOKEN", "required": true, "resolvers": ["gh:github.com"]
                        }]
                    }),
                )
                .await;
                assert_eq!(status, StatusCode::CREATED, "{created}");

                let request_profile = || async {
                    let response = app
                        .clone()
                        .oneshot(
                            axum::http::Request::get("/v1/rooms/persistent/rt-hq/profile")
                                .body(axum::body::Body::empty())
                                .unwrap(),
                        )
                        .await
                        .unwrap();
                    assert_eq!(response.status(), StatusCode::OK);
                    let bytes = response.into_body().collect().await.unwrap().to_bytes();
                    assert!(!String::from_utf8_lossy(&bytes).contains("fixture-secret"));
                    serde_json::from_slice::<Value>(&bytes).unwrap()
                };

                let profile = request_profile().await;
                assert_eq!(
                    profile["credential_slots"],
                    json!([{
                        "name": "GH_TOKEN", "required": true, "status": "resolved"
                    }])
                );
                assert_eq!(blocking_slot(&state, &room).await.unwrap(), None);

                std::fs::remove_file(login).unwrap();
                assert_eq!(
                    request_profile().await["credential_slots"][0]["status"],
                    "missing"
                );
                assert_eq!(
                    blocking_slot(&state, &room).await.unwrap().as_deref(),
                    Some("GH_TOKEN")
                );
            })
            .await;
    }

    #[tokio::test]
    async fn profile_route_replays_before_revoked_resource_validation() {
        use crate::tests::{isolated_room_fixture_state, TestEnvRestore, AUTO_CONVENE_ENV_LOCK};
        use ocean_store::{
            GrantRoomResourceInput, ResourceAccessMode, ResourceStatus, RoomStore,
            SetResourceStatusInput,
        };

        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&[
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
        ]);
        let tmp = tempfile::tempdir().unwrap();
        let state = isolated_room_fixture_state(&tmp);
        let room = RoomKey::new("profile-replay-route");
        let grant_decision = uuid::Uuid::new_v4().to_string();
        let grant = state.rooms.write(|store| {
            store
                .create(room.clone(), "Profile replay", None, Utc::now())
                .unwrap();
            store
                .grant_room_resource(
                    &room,
                    GrantRoomResourceInput {
                        display_name: "Fixture folder".into(),
                        local_root: tmp
                            .path()
                            .canonicalize()
                            .unwrap()
                            .to_string_lossy()
                            .into_owned(),
                        access_mode: ResourceAccessMode::Read,
                        authorized_agent_member_ids: vec!["helper".into()],
                        expires_at: None,
                        granted_by: "fixture-operator".into(),
                        decision_id: grant_decision.clone(),
                        request_digest: "fixture-grant".into(),
                    },
                    Utc::now(),
                )
                .unwrap()
                .0
        });
        let app = crate::room_routes().with_state(state.clone());
        let body = json!({
            "decision_id": uuid::Uuid::new_v4().to_string(),
            "repos": [{"alias": "source", "remote": "https://example.com/repo", "resource_id": grant.resource_id}],
            "default_resource_id": grant.resource_id,
            "agent_defaults": {"helper": grant.resource_id},
        });
        let (status, original) = put_profile_route(app.clone(), &room, body.clone()).await;
        assert_eq!(status, StatusCode::CREATED, "{original}");
        assert_eq!(original["changed"], true);

        state
            .rooms
            .write(|store| {
                store.set_room_resource_status(
                    &room,
                    &grant.resource_id,
                    SetResourceStatusInput {
                        status: ResourceStatus::Revoked,
                        actor: "fixture-operator".into(),
                        decision_id: uuid::Uuid::new_v4().to_string(),
                        request_digest: "fixture-revoke".into(),
                    },
                    Utc::now(),
                )
            })
            .unwrap();
        let before = state
            .rooms
            .read(|store| store.transcript(&room, None))
            .unwrap();

        let (status, retry) = put_profile_route(app.clone(), &room, body.clone()).await;
        assert_eq!(status, StatusCode::OK, "{retry}");
        assert_eq!(retry["changed"], false);
        assert_eq!(retry["profile"], original["profile"]);

        let mut mismatch = body.clone();
        mismatch["repos"][0]["remote"] = json!("https://example.com/different");
        let (status, rejected) = put_profile_route(app.clone(), &room, mismatch).await;
        assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
        assert_eq!(rejected["error"], "decision_replay_mismatch");

        let mut cross_ledger = body.clone();
        cross_ledger["decision_id"] = json!(grant_decision);
        let (status, rejected) = put_profile_route(app.clone(), &room, cross_ledger).await;
        assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
        assert_eq!(rejected["error"], "decision_replay_mismatch");

        let fresh_decision = uuid::Uuid::new_v4().to_string();
        let mut fresh = body;
        fresh["decision_id"] = json!(fresh_decision);
        let (status, rejected) = put_profile_route(app, &room, fresh).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");
        assert_eq!(rejected["error"], "resource_not_found");
        state.rooms.read(|store| {
            assert!(store
                .room_profile_decision(&room, &fresh_decision)
                .unwrap()
                .is_none());
            assert_eq!(
                profile_projection(&store.room_profile(&room).unwrap().unwrap()),
                original["profile"]
            );
            assert_eq!(store.transcript(&room, None).unwrap(), before);
        });
    }

    fn slot(name: &str, required: bool, resolvers: &[&str]) -> CredentialSlot {
        CredentialSlot {
            name: name.into(),
            purpose: String::new(),
            required,
            resolvers: resolvers.iter().map(|r| r.to_string()).collect(),
        }
    }

    #[test]
    fn bounded_text_trims_and_enforces_single_line_char_bounds() {
        let code = "invalid_test_text";

        // Surrounding whitespace is trimmed away and the trimmed value wins.
        assert_eq!(bounded_text("  pivot  ", 32, code).unwrap(), "pivot");
        assert_eq!(bounded_text("\t pad \n", 32, code).unwrap(), "pad");

        // Empty and whitespace-only values are rejected.
        for blank in ["", "   ", "\t"] {
            assert_eq!(
                bounded_text(blank, 32, code).unwrap_err().code(),
                code,
                "{blank:?}"
            );
        }

        // The bound is counted in chars, not bytes: "ééé" is 3 chars but 6
        // bytes, so it fits max_chars = 3 while "éééé" (4 chars) does not.
        assert_eq!(bounded_text("ééé", 3, code).unwrap(), "ééé");
        assert_eq!(
            bounded_text("éééé", 3, code).unwrap_err().code(),
            code,
            "4 chars over a 3-char bound"
        );

        // Inner control characters and row-forging brackets are rejected.
        for bad in ["a\nb", "a\tb", "a[b", "a]b"] {
            assert_eq!(
                bounded_text(bad, 32, code).unwrap_err().code(),
                code,
                "{bad:?}"
            );
        }

        // The error carries whichever code the caller passed in.
        assert_eq!(
            bounded_text("", 8, "invalid_other_text")
                .unwrap_err()
                .code(),
            "invalid_other_text"
        );
    }

    #[test]
    fn a_remote_must_be_a_url_or_scp_target_and_never_a_path() {
        for ok in [
            "https://github.com/org/repo.git",
            "ssh://git@github.com/org/repo",
            "git@github.com:org/repo.git",
            "http://gitea.local/o/r",
        ] {
            assert_eq!(repo_remote(ok).unwrap(), ok, "{ok}");
        }
        for bad in [
            "/Users/someone/dev/repo",
            "./repo",
            "~/repo",
            "file:///tmp/repo",
            "org/repo",
            "https://",
            "git@github.com",
            "https://x.y/repo with space",
            "ftp://host/repo",
        ] {
            assert_eq!(
                repo_remote(bad).unwrap_err().code(),
                "invalid_repo_remote",
                "{bad}"
            );
        }
    }

    #[test]
    fn resolver_grammar_accepts_only_supported_targets() {
        for ok in [
            "oauth:claude-code",
            "env:GH_TOKEN",
            "env:_X1",
            "keychain:ocean/GH_TOKEN",
            "gh:github.com",
        ] {
            assert_eq!(resolver(ok).unwrap(), ok);
        }
        for bad in [
            "GH_TOKEN",
            "oauth:",
            "oauth:Claude Code",
            "env:1ABC",
            "env:has-dash",
            "keychain:noslash",
            "vault:secret/x",
            "keychain:a/b c",
            "gh:example.com",
            "gh:github.com --show-token",
        ] {
            assert_eq!(
                resolver(bad).unwrap_err().code(),
                "invalid_resolver",
                "{bad}"
            );
        }
    }

    #[tokio::test]
    async fn env_resolver_reports_presence_only() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::env::set_var("OCEAN_TEST_SLOT_PRESENT", "not-a-real-secret");
        std::env::remove_var("OCEAN_TEST_SLOT_ABSENT");
        let statuses = resolve_slots(
            &[
                slot("A", true, &["env:OCEAN_TEST_SLOT_PRESENT"]),
                slot("B", true, &["env:OCEAN_TEST_SLOT_ABSENT"]),
                slot(
                    "C",
                    false,
                    &["env:OCEAN_TEST_SLOT_ABSENT", "env:OCEAN_TEST_SLOT_PRESENT"],
                ),
            ],
            tmp.path(),
        )
        .await;
        assert_eq!(statuses[0].status, "resolved");
        assert_eq!(
            statuses[0].resolver.as_deref(),
            Some("env:OCEAN_TEST_SLOT_PRESENT")
        );
        assert!(!statuses[0].blocks_admission());
        assert_eq!(statuses[1].status, "missing");
        assert!(statuses[1].blocks_admission());
        assert_eq!(
            statuses[2].status, "resolved",
            "second resolver may satisfy"
        );
        assert!(!statuses[2].blocks_admission(), "optional never blocks");
        let rendered = serde_json::to_string(&statuses).unwrap();
        assert!(!rendered.contains("not-a-real-secret"));
        std::env::remove_var("OCEAN_TEST_SLOT_PRESENT");
    }

    #[tokio::test]
    async fn oauth_resolver_reads_block_presence_and_expiry_never_the_token() {
        let tmp = tempfile::TempDir::new().unwrap();
        let future_ms = (Utc::now().timestamp() + 3_600) * 1_000;
        let past_secs = Utc::now().timestamp() - 3_600;
        std::fs::write(
            tmp.path().join("auth.json"),
            serde_json::to_vec(&json!({
                "claude-code": { "access": "sk-live-SECRET", "expires": future_ms },
                "openai-codex": { "access": "sk-old-SECRET", "expires": past_secs },
                "deepseek": { "api_key": "dk-SECRET" },
                "not-a-block": "string"
            }))
            .unwrap(),
        )
        .unwrap();
        let statuses = resolve_slots(
            &[
                slot("FRESH", true, &["oauth:claude-code"]),
                slot("LAPSED", true, &["oauth:openai-codex"]),
                slot("KEYED", true, &["oauth:deepseek"]),
                slot("NONE", true, &["oauth:kimi"]),
                slot("STRING", true, &["oauth:not-a-block"]),
                slot(
                    "FALLBACK",
                    true,
                    &["oauth:openai-codex", "oauth:claude-code"],
                ),
                slot("KC", true, &["keychain:ocean/X"]),
                slot(
                    "KC_THEN_LAPSED",
                    true,
                    &["keychain:ocean/X", "oauth:openai-codex"],
                ),
            ],
            tmp.path(),
        )
        .await;
        let by_name: BTreeMap<_, _> = statuses.iter().map(|s| (s.name.as_str(), s)).collect();
        assert_eq!(by_name["FRESH"].status, "resolved");
        assert_eq!(by_name["LAPSED"].status, "expired");
        assert_eq!(
            by_name["KEYED"].status, "resolved",
            "no expiry means a static key"
        );
        assert_eq!(by_name["NONE"].status, "missing");
        assert_eq!(by_name["STRING"].status, "missing");
        assert_eq!(by_name["FALLBACK"].status, "resolved");
        assert_eq!(
            by_name["FALLBACK"].resolver.as_deref(),
            Some("oauth:claude-code")
        );
        assert_eq!(by_name["KC"].status, "resolver_not_open");
        assert_eq!(
            by_name["KC_THEN_LAPSED"].status, "expired",
            "expired outranks not-open"
        );
        let rendered = serde_json::to_string(&statuses).unwrap();
        assert!(!rendered.contains("SECRET"), "{rendered}");
    }

    #[test]
    fn validation_refuses_phase_2c_references_and_bad_shapes_with_typed_codes() {
        let base = |extra: Value| -> PutProfileBody {
            let mut v = json!({ "decision_id": uuid::Uuid::new_v4().to_string() });
            v.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            serde_json::from_value(v).unwrap()
        };
        let code = |body: PutProfileBody| validate(body).map(|_| ()).unwrap_err().code();
        // Resource references are shape-checked here; the store transaction checks
        // new decisions against grants after resolving consumed decisions.
        assert!(validate(base(json!({"default_resource_id": "res-1"}))).is_ok());
        assert!(validate(base(json!({"agent_defaults": {"builder": "res-1"}}))).is_ok());
        assert_eq!(
            code(base(json!({"default_resource_id": "[x]"}))),
            "invalid_resource_id"
        );
        assert_eq!(
            code(base(json!({"agent_defaults": {"[click](x)": "res-1"}}))),
            "invalid_agent_member_id"
        );
        assert!(validate(base(
            json!({"repos": [{"alias": "s", "remote": "https://x.y/r", "resource_id": "res-1"}]})
        ))
        .is_ok());
        assert_eq!(
            code(base(
                json!({"repos": [{"alias": "s", "remote": "/local/path"}]})
            )),
            "invalid_repo_remote"
        );
        assert_eq!(
            code(base(json!({"repos": [
                {"alias": "s", "remote": "https://x.y/a"},
                {"alias": "s", "remote": "https://x.y/b"}]}))),
            "duplicate_repo_alias"
        );
        assert_eq!(
            code(base(
                json!({"repos": [{"alias": "[x]", "remote": "https://x.y/a"}]})
            )),
            "invalid_repo_alias"
        );
        assert_eq!(
            code(base(json!({"tools": [{"kind": "shell", "name": "bash"}]}))),
            "invalid_tool_kind"
        );
        assert_eq!(
            code(base(
                json!({"tools": [{"kind": "mcp", "name": "gh"}, {"kind": "mcp", "name": "gh"}]})
            )),
            "duplicate_tool"
        );
        assert_eq!(
            code(base(
                json!({"credential_slots": [{"name": "gh_token", "resolvers": ["env:X"]}]})
            )),
            "invalid_credential_slot_name"
        );
        assert_eq!(
            code(base(
                json!({"credential_slots": [{"name": "X", "resolvers": []}]})
            )),
            "invalid_resolver"
        );
        assert_eq!(
            code(base(
                json!({"credential_slots": [{"name": "X", "resolvers": ["vault:x"]}]})
            )),
            "invalid_resolver"
        );
        assert_eq!(
            code(base(json!({"credential_slots": [
                {"name": "X", "resolvers": ["env:A"]}, {"name": "X", "resolvers": ["env:B"]}]}))),
            "duplicate_credential_slot"
        );
        assert_eq!(
            code(base(json!({"decision_id": "not-a-uuid"}))),
            "invalid_decision_id"
        );

        // And a good body canonicalizes: allowed lists sorted+deduped.
        let (_, ok) = validate(base(json!({
            "repos": [{"alias": "source", "remote": "git@github.com:o/r.git", "default_branch": "main"}],
            "tools": [{"kind": "mcp", "name": "github", "allowed": ["b", "a", "b"]}],
            "credential_slots": [{"name": "GH_TOKEN", "required": true, "resolvers": ["env:GH_TOKEN"]}]
        })))
        .unwrap();
        assert_eq!(ok.tools[0].allowed, vec!["a", "b"]);
        assert_eq!(ok.repos[0].default_branch.as_deref(), Some("main"));
    }
}
