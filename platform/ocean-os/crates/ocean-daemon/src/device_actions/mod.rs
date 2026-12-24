//! Device action registry, dedicated SSH transport, Room and owner integration.

#[path = "../device_actions.rs"]
mod execution;
mod registry;
mod ssh;

pub(super) use execution::{admitted_device_tool, owner_action, state_dir};
pub(super) use registry::{split_grant, DeviceRegistry};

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
