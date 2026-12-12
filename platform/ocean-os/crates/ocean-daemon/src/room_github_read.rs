//! Owner-local, pinned GitHub repository reads for room turns.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;

use async_trait::async_trait;
use ocean_runtime::{AgentTool, AgentToolResult, SharedTool};
use serde_json::{json, Value};

use crate::persistent_rooms::with_rooms;
use crate::room_agent_authority::{
    authorized_github_pin, current_binding_on, GITHUB_READ_CAPABILITY as TOOL,
};
use crate::room_profile::{resolve_slot_token, GithubPin};
use crate::room_tools::{truncate_chars, RoomTurnBinding};

const API_ORIGIN: &str = "https://api.github.com";
const MAX_RESPONSE_BYTES: usize = 512 * 1024;
static READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);

pub(crate) fn granted_tool(b: &RoomTurnBinding) -> Option<SharedTool> {
    live(b)?;
    Some(tool_for(b, API_ORIGIN))
}

pub(crate) fn tool_for(b: &RoomTurnBinding, origin: &str) -> SharedTool {
    Arc::new(GithubReadTool {
        binding: b.clone(),
        origin: origin.into(),
        requests: AtomicUsize::new(0),
    })
}

fn live(b: &RoomTurnBinding) -> Option<(GithubPin, ocean_store::RoomProfile)> {
    let room = &b.admission.room;
    with_rooms(&b.state, |store| {
        let binding = current_binding_on(
            store,
            room,
            &b.admission.agent_member_id,
            b.admission.generation,
        )
        .ok()??;
        if binding.agent_definition_digest != b.admission.package.definition_digest {
            return None;
        }
        let profile = store.room_profile(room).ok()??;
        let pin = authorized_github_pin(&binding, Some(&profile))?;
        (!b.cancel.is_cancelled()).then_some((pin, profile))
    })
}

struct GithubReadTool {
    binding: RoomTurnBinding,
    origin: String,
    requests: AtomicUsize,
}

struct Request {
    path: String,
    kind: &'static str,
    list: bool,
}

fn number(args: &Value, key: &str, default: u64, max: u64) -> Result<u64, &'static str> {
    let n = args.get(key).map_or(Some(default), Value::as_u64);
    n.filter(|n| (1..=max).contains(n))
        .ok_or("number out of range")
}

fn parse(args: &Value, repo: u64) -> Result<Request, &'static str> {
    let fields = args.as_object().ok_or("invalid arguments")?;
    let (kind, dir) = match args.get("kind").and_then(Value::as_str) {
        Some("issue") => ("issue", "issues"),
        Some("pull_request") => ("pull", "pulls"),
        Some("commit") => ("commit", "commits"),
        _ => return Err("kind must be issue, pull_request or commit"),
    };
    let path = format!("/repositories/{repo}/{dir}");
    let key = if kind == "commit" { "sha" } else { "number" };
    let allowed = if fields.contains_key(key) {
        &["kind", key][..]
    } else if kind == "commit" {
        &["kind", "per_page", "page"][..]
    } else {
        &["kind", "per_page", "page", "state"][..]
    };
    if fields.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err("unexpected argument");
    }
    if let Some(id) = args.get(key) {
        let id = if kind == "commit" {
            id.as_str()
                .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or("invalid SHA")?
                .to_owned()
        } else {
            number(args, key, 1, u32::MAX.into())?.to_string()
        };
        return Ok(Request {
            path: format!("{path}/{id}"),
            kind,
            list: false,
        });
    }
    let per_page = number(args, "per_page", 30, 100)?;
    let page = number(args, "page", 1, 100)?;
    let mut path = format!("{path}?per_page={per_page}&page={page}");
    if kind != "commit" {
        match args.get("state").map_or(Some("open"), Value::as_str) {
            Some("open") => path.push_str("&state=open"),
            Some("closed") => path.push_str("&state=closed"),
            Some("all") => path.push_str("&state=all"),
            _ => return Err("state must be open, closed or all"),
        }
    }
    Ok(Request {
        path,
        kind,
        list: true,
    })
}

/// Text fields only: no diffs, file lists, attachments or profile data.
fn project(kind: &str, v: &Value, token: &str) -> Value {
    let t = |p: &str| {
        v.pointer(p)
            .and_then(Value::as_str)
            .map(|s| truncate_chars(&s.replace(token, "[redacted]"), 4_000))
    };
    if kind == "commit" {
        return json!({"sha": t("/sha"), "message": t("/commit/message"),
            "author": t("/commit/author/name"), "date": t("/commit/author/date")});
    }
    json!({"number": v.get("number").and_then(Value::as_u64), "title": t("/title"), "state": t("/state"),
        "author": t("/user/login"), "body": t("/body"),
        "is_pull_request": kind == "pull" || v.get("pull_request").is_some()})
}

impl GithubReadTool {
    async fn fetch(&self, r: &Request, token: &str) -> Result<Value, &'static str> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "upstream_error")?;
        let mut response = client
            .get(format!("{}{}", self.origin, r.path))
            .header("user-agent", "ocean-room-agent/1.0")
            .header("accept", "application/vnd.github+json")
            .bearer_auth(token)
            .send()
            .await
            .map_err(|_| "upstream_unreachable")?;
        let spent = response
            .headers()
            .get("x-ratelimit-remaining")
            .is_some_and(|v| v == "0");
        match response.status().as_u16() {
            300..=399 => return Err("redirect_refused"),
            429 => return Err("rate_limited"),
            403 if spent => return Err("rate_limited"),
            404 => return Err("not_found"),
            200..=299 => {}
            _ => return Err("upstream_error"),
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| "upstream_error")? {
            if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err("response_too_large");
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).map_err(|_| "upstream_error")
    }
}

#[async_trait]
impl AgentTool for GithubReadTool {
    fn name(&self) -> &str {
        TOOL
    }

    fn description(&self) -> &str {
        "Read GitHub issues, pull requests and commits for the approved repository. Supply number or sha to get one, or omit it to list."
    }

    fn parameters(&self) -> Value {
        json!({"type": "object", "required": ["kind"], "additionalProperties": false, "properties": {
            "kind": {"type": "string", "enum": ["issue", "pull_request", "commit"]},
            "number": {"type": "integer"}, "sha": {"type": "string"},
            "state": {"type": "string", "enum": ["open", "closed", "all"]},
            "per_page": {"type": "integer"}, "page": {"type": "integer"}}})
    }

    async fn execute(&self, _tool_call_id: &str, args: Value) -> Result<AgentToolResult, String> {
        let b = &self.binding;
        b.require_grant(TOOL, TOOL)?;
        let Some((pin, profile)) = live(b) else {
            return b.refused(
                TOOL,
                "reauthorization_required",
                "Owner must re-grant github_read",
            );
        };
        let request = parse(&args, pin.repository_id)
            .or_else(|message| b.refused(TOOL, "invalid_args", message))?;
        let token =
            resolve_slot_token(&profile, &pin.slot).or_else(|code| b.refused(TOOL, code, code))?;
        let _permit = READS
            .try_acquire()
            .or_else(|_| b.refused(TOOL, "busy", "GitHub reader busy"))?;
        // Reserve a worst-case response against the turn's 8 MiB budget.
        if self.requests.fetch_add(1, Ordering::Relaxed) >= 16 {
            return b.refused(TOOL, "budget_exceeded", "GitHub read budget exhausted");
        }
        if live(b).is_none() || !b.audit(TOOL, "admitted", "read") {
            return b.refused(
                TOOL,
                "authority_unavailable",
                "GitHub read authority unavailable",
            );
        }
        let value = tokio::select! {
            _ = b.cancel.cancelled() => Err("authority_changed"),
            result = self.fetch(&request, &token) => result,
        }
        .or_else(|code| b.refused(TOOL, code, code))?;

        let result = match value.as_array() {
            Some(items) if request.list && items.len() <= 100 => {
                json!(items
                    .iter()
                    .map(|i| project(request.kind, i, &token))
                    .collect::<Vec<_>>())
            }
            None if !request.list && value.is_object() => project(request.kind, &value, &token),
            _ => return b.refused(TOOL, "invalid_response", "invalid_response"),
        };
        let text = format!("Untrusted GitHub data:\n{result}");
        if text.len() > MAX_RESPONSE_BYTES {
            return b.refused(
                TOOL,
                "response_too_large",
                "GitHub result exceeds byte limit",
            );
        }
        if live(b).is_none() {
            return b.refused(TOOL, "authority_changed", "GitHub read authority changed");
        }
        if !b.audit(TOOL, "allowed", "read") {
            return Err("GitHub read audit unavailable".into());
        }
        Ok(AgentToolResult::text(text))
    }
}
