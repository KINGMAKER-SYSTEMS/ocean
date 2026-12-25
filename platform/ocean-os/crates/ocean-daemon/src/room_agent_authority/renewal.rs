//! Approving the changed folder of a room agent again: in one room, or in all the
//! rooms it works in at once.
//!
//! A renewal keeps the rights of each room. It never adds one: a tool that the
//! folder newly asks for is shown and stays off, and one that it no longer asks for
//! is dropped, because no approval may hold it.

use std::collections::BTreeMap;

use axum::{
    extract::{rejection::JsonRejection, Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::Utc;
use ocean_core::RoomKey;
use ocean_store::{
    ActivationPolicy, AgentBindingStatus, AuthorizeAgentInput, ContextPolicy, MemoryScope,
    RoomAgentBinding, RoomProfile,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use super::states::{AgentState, BindingFacts, Packages};
use super::{
    authorized_github_pin, bind_github_pin, cancel_superseded_locked, canonicalize,
    capability_is_grantable, capture_permit, cleanup_cancelled, decision_digest, grant_pin,
    into_response, live_device_registry, operator, parse_activation, parse_context, parse_memory,
    prove_owner_and_target, resolve_package, validate_capability_grants,
    validate_expected_definition_digest, ApiError, AuthorityDecisionDigestInput, MapOnly,
    ReauthorizeAgentBody, ResolvedPackage, GITHUB_READ_CAPABILITY,
};
use crate::device_actions::DeviceRegistry;
use crate::persistent_rooms::publish_room_wake;
use crate::AppState;

/// What an agent may do in one room.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Rights {
    activation: ActivationPolicy,
    context: ContextPolicy,
    memory: MemoryScope,
    pub(super) grants: Vec<String>,
}

impl Rights {
    /// The rights that the binding has, as far as the folder as it is now may still
    /// hold them. A right to read a repository that the room has changed since is not
    /// one to another repository.
    pub(super) fn kept(
        binding: &RoomAgentBinding,
        profile: Option<&RoomProfile>,
        package: &ResolvedPackage,
        registry: &DeviceRegistry,
    ) -> Self {
        let approved = RoomAgentBinding {
            status: AgentBindingStatus::Active,
            ..binding.clone()
        };
        let same_repository = authorized_github_pin(&approved, profile).is_some();
        Self {
            activation: binding.activation_policy,
            context: binding.context_policy,
            memory: binding.memory_scope,
            grants: binding
                .room_capability_grants
                .iter()
                .filter(|grant| {
                    package.requested_capabilities.contains(grant)
                        && capability_is_grantable(grant, registry)
                        && (*grant != GITHUB_READ_CAPABILITY || same_repository)
                })
                .cloned()
                .collect(),
        }
    }

    /// The same, changed where the request says so.
    pub(super) fn changed_by(
        binding: &RoomAgentBinding,
        profile: Option<&RoomProfile>,
        package: &ResolvedPackage,
        registry: &DeviceRegistry,
        body: ReauthorizeAgentBody,
    ) -> Result<Self, ApiError> {
        let mut rights = Self::kept(binding, profile, package, registry);
        if let Some(mut grants) = body.room_capability_grants {
            canonicalize(&mut grants)?;
            validate_capability_grants(registry, package, &grants)?;
            rights.grants = grants;
        }
        if let Some(raw) = &body.activation_policy {
            rights.activation = parse_activation(raw)?;
        }
        if let Some(raw) = &body.context_policy {
            rights.context = parse_context(raw)?;
        }
        if let Some(raw) = &body.memory_scope {
            rights.memory = parse_memory(raw)?;
        }
        Ok(rights)
    }
}

/// Approve `package` for the agent of `current` with these rights. The answer says
/// whether the decision was new.
pub(super) fn renew(
    state: &AppState,
    principal: &str,
    current: RoomAgentBinding,
    package: &ResolvedPackage,
    rights: Rights,
    decision_id: String,
) -> Result<(RoomAgentBinding, bool), ApiError> {
    let room = current.room_id;
    let digest = decision_digest(&AuthorityDecisionDigestInput {
        room_id: room.as_str(),
        agent_member_id: &current.agent_member_id,
        agent_package_id: &package.package_id,
        agent_definition_digest: &package.definition_digest,
        activation_policy: rights.activation.as_str(),
        context_policy: rights.context.as_str(),
        memory_scope: rights.memory.as_str(),
        room_capability_grants: &rights.grants,
    })?;
    let (binding, applied, audit) = state.rooms.write(|store| -> Result<_, ApiError> {
        let pin = grant_pin(store, &room, &rights.grants)?;
        let request_digest = bind_github_pin(digest, pin.as_ref())?;
        let consumed = store
            .room_agent_decision(&room, &decision_id)
            .map_err(ApiError::from)?;
        if consumed.is_none()
            && !prove_owner_and_target(
                store,
                &room,
                &current.owner_member_id,
                &current.agent_member_id,
                &package.package_id,
            )
            .map_err(ApiError::from)?
        {
            return Err(ApiError::forbidden("room_owner_required"));
        }
        store
            .remember_agent_definition(&package.definition_digest, &package.files)
            .map_err(ApiError::from)?;
        store
            .authorize_room_agent(
                &room,
                AuthorizeAgentInput {
                    agent_member_id: current.agent_member_id,
                    agent_package_id: package.package_id.clone(),
                    agent_definition_digest: package.definition_digest.clone(),
                    agent_definition_revision: package.definition_revision.clone(),
                    display_name: package.display_name.clone(),
                    owner_member_id: current.owner_member_id,
                    authorized_by: principal.to_string(),
                    activation_policy: rights.activation,
                    context_policy: rights.context,
                    memory_scope: rights.memory,
                    requested_capabilities: package.requested_capabilities.clone(),
                    room_capability_grants: rights.grants,
                    decision_id,
                    request_digest,
                },
                Utc::now(),
            )
            .map_err(ApiError::from)
    })?;
    if let Some(audit) = audit.as_ref() {
        publish_room_wake(state, &room, audit);
    }
    Ok((binding, applied))
}

#[derive(Serialize)]
struct FileChange<'a> {
    path: &'a str,
    change: &'static str,
}

fn changed_files<'a>(
    approved: &'a BTreeMap<String, String>,
    now: &'a BTreeMap<String, String>,
) -> Vec<FileChange<'a>> {
    let mut changes: Vec<_> = now
        .iter()
        .filter_map(|(path, hash)| {
            let change = match approved.get(path) {
                None => "added",
                Some(before) if before != hash => "changed",
                Some(_) => return None,
            };
            Some(FileChange { path, change })
        })
        .chain(
            approved
                .keys()
                .filter(|path| !now.contains_key(*path))
                .map(|path| FileChange {
                    path,
                    change: "removed",
                }),
        )
        .collect();
    changes.sort_by_key(|change| change.path);
    changes
}

fn without<'a>(these: &'a [String], those: &[String]) -> Vec<&'a String> {
    these.iter().filter(|one| !those.contains(one)).collect()
}

/// One room of the agent, and what was approved there.
struct RoomOfAgent {
    name: String,
    facts: BindingFacts,
    profile: Option<RoomProfile>,
    state: AgentState,
    /// None when the approval is from before the files were kept.
    approved_files: Option<BTreeMap<String, String>>,
}

impl RoomOfAgent {
    /// A renewal is for agents that stopped because their folder changed. A paused
    /// or revoked one does not come back this way.
    fn renewable(&self) -> bool {
        self.state == AgentState::Changed && self.facts.owner_eligible
    }

    fn projection(&self, package: &ResolvedPackage, registry: &DeviceRegistry) -> Value {
        let binding = &self.facts.binding;
        let kept = Rights::kept(binding, self.profile.as_ref(), package, registry);
        let (was, now) = (
            &binding.requested_capabilities,
            &package.requested_capabilities,
        );
        json!({
            "room_id": binding.room_id,
            "room_name": self.name,
            "agent_member_id": binding.agent_member_id,
            "state": self.state,
            "renewable": self.renewable(),
            "changed_files": self
                .approved_files
                .as_ref()
                .map(|approved| changed_files(approved, &package.files)),
            "added_capabilities": without(now, was),
            "removed_capabilities": without(was, now),
            "kept_grants": kept.grants,
            "dropped_grants": without(&binding.room_capability_grants, &kept.grants),
        })
    }
}

fn rooms_of(state: &AppState, package: &ResolvedPackage) -> Result<Vec<RoomOfAgent>, ApiError> {
    let packages = Packages::from([(package.package_id.clone(), Ok(package.clone()))]);
    state
        .rooms
        .read(|store| {
            store
                .rooms_of_agent_package(&package.package_id)?
                .into_iter()
                .map(|room| {
                    let digest = room.binding.agent_definition_digest.clone();
                    let profile = store.room_profile(&room.binding.room_id)?;
                    let facts = BindingFacts::read(store, room.binding, room.open)?;
                    Ok(RoomOfAgent {
                        name: room.name,
                        state: facts.state(&state.runtime, &packages),
                        facts,
                        profile,
                        approved_files: store.agent_definition_files(&digest)?,
                    })
                })
                .collect::<Result<_, ocean_store::RoomStoreError>>()
        })
        .map_err(ApiError::from)
}

/// `GET /v1/rooms/agents/{package_id}/renewal` — what changed in the folder of an
/// agent since each room approved it.
pub(crate) async fn room_agent_renewal(
    State(state): State<AppState>,
    Path(package_id): Path<String>,
) -> (StatusCode, Json<Value>) {
    into_response((|| {
        let _capture_permit = capture_permit(&state)?;
        let package = resolve_package(&package_id)?;
        let registry = live_device_registry(&state);
        let rooms = rooms_of(&state, &package)?;
        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "package_id": package.package_id,
                "display_name": package.display_name,
                "definition_digest": package.definition_digest,
                "rooms": rooms
                    .iter()
                    .map(|room| room.projection(&package, &registry))
                    .collect::<Vec<_>>(),
            }),
        ))
    })())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RenewAgentBody {
    /// The definition that the operator was shown, and the rooms.
    expected_definition_digest: String,
    room_ids: Vec<RoomKey>,
}

/// `POST /v1/rooms/agents/{package_id}/renewal` — approve the folder as it is now
/// in those of the named rooms where the agent stopped because it changed. Sending
/// it again finds nothing left to do.
pub(crate) async fn room_agent_renew(
    State(state): State<AppState>,
    Path(package_id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<MapOnly<RenewAgentBody>>, JsonRejection>,
) -> (StatusCode, Json<Value>) {
    let mut requests = state.requests.write().await;
    let mut cancelled = Vec::new();
    let result = (|| {
        let principal = operator(&state, &headers)?;
        let Json(MapOnly(body)) = body.map_err(|_| ApiError::bad_request("invalid_request"))?;
        let _capture_permit = capture_permit(&state)?;
        let package = resolve_package(&package_id)?;
        validate_expected_definition_digest(&package, Some(&body.expected_definition_digest))?;
        let registry = live_device_registry(&state);
        let rooms: Vec<Value> = rooms_of(&state, &package)?
            .into_iter()
            .filter(|room| room.renewable() && body.room_ids.contains(&room.facts.binding.room_id))
            .map(|room| {
                let binding = room.facts.binding;
                let key: RoomKey = binding.room_id.clone();
                let member = binding.agent_member_id.clone();
                let rights = Rights::kept(&binding, room.profile.as_ref(), &package, &registry);
                let decision = Uuid::new_v4().to_string();
                let renewed = renew(&state, principal.id(), binding, &package, rights, decision);
                if let Ok((binding, _)) = &renewed {
                    cancelled.extend(cancel_superseded_locked(
                        &mut requests,
                        &key,
                        &member,
                        binding.generation,
                    ));
                }
                json!({
                    "room_id": key,
                    "room_name": room.name,
                    "agent_member_id": member,
                    "renewed": renewed.is_ok(),
                    "error": renewed.as_ref().err().map(ApiError::code),
                })
            })
            .collect();
        Ok((StatusCode::OK, json!({"ok": true, "rooms": rooms})))
    })();
    drop(requests);
    cleanup_cancelled(&state, cancelled).await;
    into_response(result)
}

#[cfg(test)]
mod tests;
