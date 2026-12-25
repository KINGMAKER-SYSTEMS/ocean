//! Turn-bound access to the home daemon's AgentsWorld control API.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use std::sync::{Arc, LazyLock, Mutex};

use async_trait::async_trait;
use ocean_runtime::{AgentTool, AgentToolResult, SharedTool};
use serde_json::{json, Value};

use super::{agentsworld_url, truncate_chars};
use crate::persistent_rooms::with_rooms;
use crate::room_agent_authority::{self, current_binding_on, RoomAgentAdmission};
use crate::AppState;

const MAX_CALLS_PER_HOUR: usize = 20;
const HOUR: Duration = Duration::from_secs(3600);
const MAX_REPLY_BYTES: usize = 2 * 1024 * 1024;
const CLIENT: &str = "ocean-room-agent";

/// The public grant names are also the model tool names. The URL operation
/// comes exclusively from this catalog.
const LEVERS: &[(&str, &str, &str)] = &[
    ("agentsworld_status", "status", "Read this floor's status."),
    ("agentsworld_list_jobs", "list_jobs", "List jobs on this floor."),
    ("agentsworld_job", "job", "Read one job on this floor."),
    (
        "agentsworld_stop_job",
        "stop_job",
        "Stop a job on this floor. If the owner has not clearly asked for this stop, ask one short question first.",
    ),
    ("agentsworld_retry_job", "retry_job", "Retry a job on this floor."),
    ("agentsworld_answer_job", "answer_job", "Submit the owner's answer to a parked job on this floor."),
    (
        "agentsworld_land_pr",
        "land_pr",
        "Hand a PR to this floor's land operation. The floor checks CI and merges only when green. If the owner has not clearly asked to land this PR, ask one short question first.",
    ),
    (
        "agentsworld_pause_all",
        "pause_all",
        "Pause new work on this floor. If the owner has not clearly asked for the pause, ask one short question first.",
    ),
    ("agentsworld_resume_all", "resume_all", "Resume new work on this floor."),
];

type CallWindows = HashMap<String, VecDeque<Instant>>;
static CALLS: LazyLock<Mutex<CallWindows>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn take_slot(calls: &mut CallWindows, agent: &str, now: Instant) -> bool {
    calls.retain(|_, window| {
        while window
            .front()
            .is_some_and(|first| now.duration_since(*first) >= HOUR)
        {
            window.pop_front();
        }
        !window.is_empty()
    });
    let window = calls.entry(agent.to_owned()).or_default();
    if window.len() >= MAX_CALLS_PER_HOUR {
        return false;
    }
    window.push_back(now);
    true
}

pub(crate) fn grantable(name: &str) -> bool {
    LEVERS.iter().any(|(grant, _, _)| *grant == name)
}

pub(crate) fn tools(state: &AppState, admission: &RoomAgentAdmission) -> Vec<SharedTool> {
    LEVERS
        .iter()
        .filter(|(grant, _, _)| admission.effective_capabilities.iter().any(|c| c == grant))
        .map(|&(name, op, description)| {
            Arc::new(FloorLever {
                state: state.clone(),
                admission: admission.clone(),
                name,
                op,
                description,
            }) as SharedTool
        })
        .collect()
}

struct FloorLever {
    state: AppState,
    admission: RoomAgentAdmission,
    name: &'static str,
    op: &'static str,
    description: &'static str,
}

impl FloorLever {
    fn audit(&self, outcome: &str, reason: &str) -> bool {
        room_agent_authority::append_remote_output_outcome(
            &self.state,
            &self.admission,
            outcome,
            &format!("room_tool_{}_{reason}", self.name),
        )
        .is_ok()
    }

    fn refuse(&self, reason: &str, message: impl Into<String>) -> String {
        if !self.audit("refused", reason) {
            tracing::warn!(room = %self.admission.room, agent = %self.admission.agent_member_id,
                tool = self.name, "room tool refusal audit unavailable");
        }
        message.into()
    }

    fn current_actor(&self) -> Option<String> {
        if self.admission.operation_cancel.is_cancelled() {
            return None;
        }
        with_rooms(&self.state, |store| {
            let binding = current_binding_on(
                store,
                &self.admission.room,
                &self.admission.agent_member_id,
                self.admission.generation,
            )
            .ok()??;
            if !binding
                .effective_capabilities()
                .iter()
                .any(|grant| grant == self.name)
            {
                return None;
            }
            let access = store.room_access(&self.admission.room).ok()?;
            let display_name = if access.state == ocean_core::RoomAccessState::Local {
                store
                    .room_participants(&self.admission.room)
                    .ok()?
                    .into_iter()
                    .find(|member| member.id == self.admission.agent_member_id)?
                    .display_name
            } else {
                access
                    .members
                    .into_iter()
                    .find(|member| member.member_id == self.admission.agent_member_id)?
                    .display_name
            };
            (!display_name.trim().is_empty()).then_some(display_name)
        })
    }

    fn validate(&self, args: &Value) -> Result<(), String> {
        let schema = self.parameters();
        let args = args
            .as_object()
            .ok_or("Pass an object of lever arguments")?;
        for key in schema["required"]
            .as_array()
            .expect("required argument list")
        {
            let key = key.as_str().expect("argument name");
            if !args.contains_key(key) {
                return Err(format!("Missing argument: {key}"));
            }
        }
        for (key, value) in args {
            if schema["properties"].get(key).is_none() {
                return Err(format!("Unexpected lever argument: {key}"));
            }
            let valid = match key.as_str() {
                "pr" | "requeue" => value.is_boolean(),
                "number" => value.as_u64().is_some_and(|n| n > 0),
                "limit" => value.as_u64().is_some_and(|n| (1..=500).contains(&n)),
                "hours" => value.as_f64().is_some_and(|n| n > 0.0),
                "state" => value.as_array().is_some_and(|states| {
                    states.len() <= 16 && states.iter().all(|state| short_text(state, 32))
                }),
                _ => short_text(value, 500),
            };
            if !valid {
                return Err(format!("Invalid lever argument: {key}"));
            }
        }
        Ok(())
    }
}

fn short_text(value: &Value, max: usize) -> bool {
    value
        .as_str()
        .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= max)
}

#[async_trait]
impl AgentTool for FloorLever {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        self.description
    }

    fn writes_files(&self) -> bool {
        false
    }

    fn parameters(&self) -> Value {
        let reference = json!({"type": "string", "description": "A job ID or owner/repo#number."});
        let repo = json!({"type": "string", "description": "Repository owner/name."});
        let reason = json!({"type": "string", "maxLength": 500});
        let (properties, required) = match self.op {
            "list_jobs" => (
                json!({
                    "repo": repo,
                    "state": {"type": "array", "items": {"type": "string"}},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 500}
                }),
                json!([]),
            ),
            "job" => (
                json!({"ref": reference, "pr": {"type": "boolean"}}),
                json!(["ref"]),
            ),
            "retry_job" => (json!({"ref": reference}), json!(["ref"])),
            "stop_job" => (
                json!({
                    "ref": reference, "reason": reason, "requeue": {"type": "boolean"}
                }),
                json!(["ref"]),
            ),
            "answer_job" => (
                json!({
                    "ref": reference, "answer": {"type": "string", "maxLength": 500}
                }),
                json!(["ref", "answer"]),
            ),
            "land_pr" => (
                json!({
                    "repo": repo, "number": {"type": "integer", "minimum": 1}
                }),
                json!(["repo", "number"]),
            ),
            "pause_all" => (
                json!({
                    "reason": reason, "hours": {"type": "number", "exclusiveMinimum": 0}
                }),
                json!([]),
            ),
            _ => (json!({}), json!([])),
        };
        json!({
            "type": "object", "properties": properties, "required": required,
            "additionalProperties": false
        })
    }

    fn explicit_permission_preview(&self, args: &Value) -> Result<Option<Value>, String> {
        if matches!(self.op, "stop_job" | "answer_job" | "land_pr" | "pause_all") {
            self.validate(args)
                .map_err(|error| self.refuse("invalid_args", error))?;
            Ok(Some(args.clone()))
        } else {
            Ok(None)
        }
    }

    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        let actor = self.current_actor().ok_or_else(|| {
            self.refuse(
                "not_granted",
                "This lever requires a current grant from the agent's owner.",
            )
        })?;
        self.validate(&args)
            .map_err(|error| self.refuse("invalid_args", error))?;
        let base = agentsworld_url().ok_or_else(|| {
            self.refuse(
                "unconfigured",
                "Set OCEAN_AGENTSWORLD_URL to the home floor's loopback API.",
            )
        })?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(40))
            .build()
            .map_err(|_| self.refuse("client_error", "Could not build the floor API client."))?;
        let request = client
            .post(format!("{base}/api/v1/ops/{}", self.op))
            .header("X-Factory-Client", CLIENT)
            .header("X-Factory-Actor", actor)
            .query(&[("wait", "30")])
            .json(&args)
            .build()
            .map_err(|_| self.refuse("invalid_request", "Could not build the floor request."))?;
        // Key by the home package, so seating the same agent in another room or
        // reauthorizing it does not buy a second allowance.
        let allowed = CALLS.lock().is_ok_and(|mut calls| {
            take_slot(
                &mut calls,
                &self.admission.package.package_id,
                Instant::now(),
            )
        });
        if !allowed {
            return Err(self.refuse(
                "hourly_cap",
                "This agent's hourly floor allowance is exhausted.",
            ));
        }
        // Persist the attempt before I/O, including calls whose turn gets
        // cancelled while the floor is processing them.
        if !self.audit("attempted", "dispatch") {
            return Err(self.refuse("audit_unavailable", "Could not record the floor call."));
        }
        let reply = tokio::select! {
            biased;
            _ = self.admission.operation_cancel.cancelled() => {
                return Err(self.refuse("authority_changed", "The floor call was interrupted."));
            }
            reply = send(&client, request) => reply,
        };
        let (status, payload) = reply.map_err(|error| {
            self.refuse(
                "response_unavailable",
                format!("{error} The floor may have received the request."),
            )
        })?;
        if !status.is_success() || payload["ok"] != true {
            let reason = payload["error"].as_str().unwrap_or("Check the home floor.");
            return Err(self.refuse(
                "floor_refused",
                format!(
                    "AgentsWorld refused {} (HTTP {status}). {}",
                    self.op,
                    truncate_chars(reason, 500)
                ),
            ));
        }
        let pending = status == reqwest::StatusCode::ACCEPTED || payload["pending"] == true;
        let (outcome, reason) = if pending {
            ("pending", "queued")
        } else {
            ("allowed", "succeeded")
        };
        if !self.audit(outcome, reason) {
            tracing::warn!(room = %self.admission.room, tool = self.name, "room tool result audit unavailable");
        }
        let prefix = if pending {
            "Queued by AgentsWorld. Completion is pending."
        } else {
            "AgentsWorld replied."
        };
        Ok(AgentToolResult::text(format!(
            "{prefix}\n{}",
            truncate_chars(&payload.to_string(), 16_000)
        )))
    }
}

async fn send(
    client: &reqwest::Client,
    request: reqwest::Request,
) -> Result<(reqwest::StatusCode, Value), &'static str> {
    let mut response = client
        .execute(request)
        .await
        .map_err(|_| "AgentsWorld did not answer.")?;
    let status = response.status();
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "AgentsWorld's reply was interrupted.")?
    {
        if chunk.len() > MAX_REPLY_BYTES - body.len() {
            return Err("AgentsWorld's reply was too large.");
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body)
        .map(|payload| (status, payload))
        .map_err(|_| "AgentsWorld did not return a JSON reply.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agentsworld_floor_catalog_matches_reserved_turn_tool_names() {
        let reserved = ocean_agent::ROOM_TURN_TOOL_NAMES
            .into_iter()
            .filter(|name| name.starts_with("agentsworld_"))
            .collect::<Vec<_>>();
        assert_eq!(
            reserved,
            LEVERS.iter().map(|(name, _, _)| *name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn grantable_accepts_every_lever_grant_name() {
        for (grant, _, _) in LEVERS {
            assert!(grantable(grant), "{grant} must be grantable");
        }
    }

    #[test]
    fn grantable_rejects_unknown_malformed_and_url_op_names() {
        for name in [
            "",
            "agentsworld_",
            "AGENTSWORLD_STATUS",
            "agentsworld_status ",
            "agentsworld_delete_repo",
            "status",
            "land_pr",
        ] {
            assert!(!grantable(name), "{name:?} must not be grantable");
        }
    }

    #[test]
    fn agentsworld_floor_allowance_is_rolling_and_shared_by_the_agent() {
        let now = Instant::now();
        let mut calls = CallWindows::new();
        for _ in 0..MAX_CALLS_PER_HOUR {
            assert!(take_slot(&mut calls, "agent", now));
        }
        assert!(!take_slot(
            &mut calls,
            "agent",
            now + HOUR - Duration::from_secs(1)
        ));
        assert!(take_slot(
            &mut calls,
            "other",
            now + HOUR - Duration::from_secs(1)
        ));
        assert!(take_slot(&mut calls, "agent", now + HOUR));
        assert_eq!(calls["agent"].len(), 1);
    }

    #[test]
    fn short_text_rejects_blank_strings() {
        for text in ["", "   ", "\t\n "] {
            assert!(!short_text(&json!(text), 500), "{text:?} must be rejected");
        }
    }

    #[test]
    fn short_text_rejects_non_string_values() {
        for value in [json!(42), json!(null), json!({"a": "b"}), json!(["a"])] {
            assert!(!short_text(&value, 500), "{value} must be rejected");
        }
    }

    #[test]
    fn short_text_accepts_exactly_max_chars_and_rejects_one_more() {
        assert!(short_text(&json!("a".repeat(500)), 500));
        assert!(!short_text(&json!("a".repeat(501)), 500));
    }

    #[test]
    fn short_text_counts_chars_not_bytes() {
        let text = "é".repeat(500);
        assert!(text.len() > 500);
        assert!(short_text(&json!(text), 500));
        assert!(!short_text(&json!("é".repeat(501)), 500));
    }
}
