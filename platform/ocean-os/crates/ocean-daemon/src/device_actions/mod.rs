//! Device action registry, dedicated SSH transport, Room, chat and owner integration.

mod chat;
#[path = "../device_actions.rs"]
mod execution;
mod joined;
mod registry;
mod ssh;
mod uses;

pub(super) use chat::chat_device_tool;
pub(super) use execution::{admitted_device_tool, owner_action, SSH};
pub(super) use registry::{split_grant, valid_name, DeviceRegistry, Joined};

/// A host key that no machine has, in the form `devices.toml` needs.
#[cfg(test)]
pub(super) const TEST_HOST_KEY: &str = concat!(
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAA",
    "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
);

/// A `devices.toml` with one device, `workbench`, that can only be asked for
/// its `status`.
#[cfg(test)]
pub(super) fn test_devices() -> String {
    format!(
        r#"[devices.workbench]
host = "workbench.example"
user = "gate"
host_key = "{TEST_HOST_KEY}"
identity_file = "/keys/workbench"
[[devices.workbench.actions]]
name = "status"
argv = ["status", "--requester", "{{requester}}"]
"#
    )
}
