//! Whether a room agent can answer, worked out when somebody asks. The binding
//! says what was approved; the folder on this computer, the model and the room say
//! what is left of it, and they change without telling the binding.

use std::collections::{BTreeMap, BTreeSet};

use ocean_core::RoomAgentSettings;
use ocean_store::{AgentBindingStatus, RoomAgentBinding, RoomStoreError, SqliteRoomStore};
use serde::Serialize;

use super::{binding_owner_eligible, resolve_package, ApiError, ResolvedPackage};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AgentState {
    Ready,
    RoomClosed,
    Revoked,
    /// This computer has no such agent folder.
    FolderMissing,
    FolderUnreadable,
    Suspended,
    /// The folder is not the one that was approved.
    Changed,
    ModelUnavailable,
}

/// What the store knows of one binding.
pub(super) struct BindingFacts {
    pub(super) binding: RoomAgentBinding,
    pub(super) owner_eligible: bool,
    settings: RoomAgentSettings,
    room_open: bool,
}

pub(super) type Packages = BTreeMap<String, Result<ResolvedPackage, ApiError>>;

impl BindingFacts {
    pub(super) fn read(
        store: &mut SqliteRoomStore,
        binding: RoomAgentBinding,
        room_open: bool,
    ) -> Result<Self, RoomStoreError> {
        let room = binding.room_id.clone();
        // A closed room has no owner to ask for, and none of its agents answers.
        let (owner_eligible, settings) = if room_open {
            (
                binding_owner_eligible(store, &room, &binding)?,
                store.room_agent_settings(&room, &binding.agent_member_id)?,
            )
        } else {
            (false, RoomAgentSettings::default())
        };
        Ok(Self {
            binding,
            owner_eligible,
            settings,
            room_open,
        })
    }

    pub(super) fn state(
        &self,
        runtime: &ocean_agent::AgentRuntime,
        packages: &Packages,
    ) -> AgentState {
        if !self.room_open {
            return AgentState::RoomClosed;
        }
        let status = self.binding.status;
        if status == AgentBindingStatus::Revoked {
            return AgentState::Revoked;
        }
        let package = match packages.get(&self.binding.agent_package_id) {
            Some(Ok(package)) => package,
            Some(Err(error)) if error.code() == "agent_package_not_found" => {
                return AgentState::FolderMissing
            }
            _ => return AgentState::FolderUnreadable,
        };
        if status == AgentBindingStatus::Suspended {
            AgentState::Suspended
        } else if status == AgentBindingStatus::Stale
            || self.binding.agent_definition_digest != package.definition_digest
        {
            AgentState::Changed
        } else if no_model_may_answer(runtime, package, &self.settings) {
            AgentState::ModelUnavailable
        } else {
            AgentState::Ready
        }
    }
}

/// The folders behind these bindings, each read once and away from the threads
/// that answer requests.
pub(super) async fn packages(bindings: &[BindingFacts]) -> Result<Packages, ApiError> {
    let ids: BTreeSet<String> = bindings
        .iter()
        .map(|facts| facts.binding.agent_package_id.clone())
        .collect();
    tokio::task::spawn_blocking(move || {
        ids.into_iter()
            .map(|id| {
                let package = resolve_package(&id);
                (id, package)
            })
            .collect()
    })
    .await
    .map_err(|_| ApiError::internal("agent_package_read_failed"))
}

/// The model of an agent in a room: the room's own choice when a turn can resolve
/// it, else the one its folder names. Picker membership or readiness would reject
/// valid legacy routes and change failover semantics.
pub(super) fn model(
    runtime: &ocean_agent::AgentRuntime,
    package: &ResolvedPackage,
    settings: &RoomAgentSettings,
) -> Option<String> {
    settings
        .model
        .clone()
        .filter(|model| runtime.model_is_routable(model))
        .or_else(|| package.model.clone())
}

/// Whether a turn would fail before it reaches a model: the agent's own cannot be
/// resolved, and its folder says that not just any other may stand in.
pub(super) fn no_model_may_answer(
    runtime: &ocean_agent::AgentRuntime,
    package: &ResolvedPackage,
    settings: &RoomAgentSettings,
) -> bool {
    package.fallback.is_some()
        && model(runtime, package, settings).is_some_and(|model| !runtime.model_is_routable(&model))
}
