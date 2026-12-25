//! The owner's machines in the owner's own chats.
//!
//! Every action in `devices.toml` is offered to a turn that a person sends from
//! a screen where they can answer. Which screens those are is a field of
//! [`ocean_core::clients::Client`]; `harness_profile::machines` asks it.

use std::{path::PathBuf, sync::Arc};

use ocean_agent::DeviceToolHandle;
use ocean_core::SessionId;
use ocean_runtime::SharedTool;
use tokio_util::sync::CancellationToken;

use super::{
    execution::{device_tool, Caller, DeviceToolBinding, SSH},
    DeviceRegistry,
};
use crate::AppState;

/// Every turn of a chat pays for the list of actions, so it ends here. The
/// first ones in the file are offered.
const MOST_OFFERED: usize = 40;

const INTRODUCTION: &str =
    "Ask one of the owner's machines to run one of the commands that the owner agreed to. \
     You never write the command: choose `device` and `action` below and pass the declared \
     arguments in `args`. An action marked `read` runs at once; one marked `write` asks the \
     person first. A failure is reported once and is never retried. Granted actions:";

/// The device tool of a chat turn that lasts until `cancel`. `None` without
/// machines.
pub(crate) fn chat_device_tool(
    state: &AppState,
    session_id: SessionId,
    cancel: &CancellationToken,
) -> Option<DeviceToolHandle> {
    let state_dir = ocean_providers::default_state_dir();
    DeviceToolHandle::new(tool(state, session_id, cancel, state_dir, SSH.into())?)
}

pub(super) fn tool(
    state: &AppState,
    session_id: SessionId,
    cancel: &CancellationToken,
    state_dir: Option<PathBuf>,
    ssh_program: PathBuf,
) -> Option<SharedTool> {
    let registry = match DeviceRegistry::load(state.runtime.config_dir()) {
        Ok(registry) => registry,
        Err(error) => {
            tracing::warn!(%error, "devices.toml is refused, so this chat has no machines");
            return None;
        }
    };
    let mut grants = registry.grant_ids();
    let left_out = grants.len().saturating_sub(MOST_OFFERED);
    if left_out > 0 {
        tracing::info!(
            left_out,
            "devices.toml has more actions than a chat is offered"
        );
        grants.truncate(MOST_OFFERED);
    }
    let binding = DeviceToolBinding {
        state: state.clone(),
        caller: Caller::Chat {
            session_id,
            cancel: cancel.clone(),
        },
        registry: Arc::new(registry),
        grants,
        state_dir,
        ssh_program,
    };
    device_tool(INTRODUCTION, binding)
}

#[cfg(all(test, unix))]
mod tests;
