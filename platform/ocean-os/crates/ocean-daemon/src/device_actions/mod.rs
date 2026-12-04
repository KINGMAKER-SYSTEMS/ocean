//! Device actions for room agents (#526): one guarded path from a room agent
//! to a declared action on a daemon-registered device.
//!
//! `registry.rs` owns the daemon-owned `devices.toml` contract (per-device ssh
//! alias and dedicated identity path, fixed-word argv templates, typed argument
//! validation, reasons, caps and cooldowns). Grants are the existing Room
//! capability grants (`device:<device>:<action>`) and are matched in
//! `room_agent_authority.rs`; that module is this file's only consumer.
//!
//! Execution is dormant: nothing here dials a device, and no route or room tool
//! reaches this module until the Room integration lands.

pub(super) mod registry;
pub(super) mod ssh;

/// The surface `room_agent_authority.rs` matches grants against. Nothing else
/// in the daemon reaches into the registry until the Room tool lands.
pub(super) use registry::{split_grant, DeviceRegistry};
