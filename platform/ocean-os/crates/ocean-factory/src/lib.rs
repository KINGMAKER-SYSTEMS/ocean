//! In-process, typed factory dispatch. No shell commands cross the peer boundary.
pub mod checkout;
pub mod dispatch;
pub mod github_merge;
pub mod harness;
#[cfg(target_os = "macos")]
pub mod macos_sandbox;
pub mod placement;
pub mod provider_broker;
