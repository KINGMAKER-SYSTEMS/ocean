//! `ocean-lsp` — code intelligence for the agent loop (W5 of the OMP port).
//!
//! One `lsp` tool, action-dispatched, backed by the workspace's own language
//! servers (rust-analyzer, typescript-language-server, pyright, gopls),
//! auto-detected by root marker + binary-on-`$PATH`. All chats share the few
//! running servers ([`Servers`]), and hear after a round which errors their changes
//! brought ([`NewErrors`]); diagnostics dedupe through a
//! session-scoped [`DiagnosticsLedger`] so the model only reads NEW problems.
//!
//! Registered through the same [`CapabilityProvider`] seam as MCP —
//! `ocean-lsp` depends UP into `ocean-runtime`, never the reverse.
//!
//! [`CapabilityProvider`]: ocean_runtime::capability::CapabilityProvider

pub mod client;
pub mod framing;
pub mod ledger;
pub mod new_errors;
pub mod provider;
pub mod running;
pub mod servers;
pub mod tool;
mod workspace_edit;

pub use client::LspClient;
pub use ledger::DiagnosticsLedger;
pub use new_errors::NewErrors;
pub use provider::LspProvider;
pub use running::Servers;
pub use servers::{detect, ServerDef, SERVERS};
pub use tool::LspTool;
