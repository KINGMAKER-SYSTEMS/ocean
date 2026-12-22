//! Device action registry, dedicated SSH transport, and Room integration.

#[path = "../device_actions.rs"]
mod execution;
mod registry;
mod ssh;

pub(super) use execution::{admitted_device_tool, state_dir};
pub(super) use registry::{split_grant, DeviceRegistry};
