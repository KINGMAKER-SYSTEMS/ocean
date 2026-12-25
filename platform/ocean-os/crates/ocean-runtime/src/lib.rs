//! `ocean-runtime` — Agent runtime with tool calling.
//!
//! Provides:
//! - [`AgentTool`] / [`AgentToolResult`] for defining tools
//! - [`AgentConfig`] for configuring a run, plus a [`PermissionPolicy`] hook
//! - [`run_agent`] / [`run_agent_with_history`] — the agent loop
//! - Builtin tools under [`tools`]

pub mod agent_loop;
pub mod output_economy;
pub mod output_meta;

pub mod artifacts;
mod called_tools;
pub mod capability;
pub mod context_checkpoint;
#[cfg(unix)]
pub mod documents;
pub mod error;
pub mod fake_tool_provider;
pub mod jobs;
mod pictures;
pub mod private_files;
pub mod progress;
pub mod reading;
mod repeat_guard;
mod request_measure;
pub mod round_listener;
mod round_retry;
mod source_outline;
mod step_warnings;
mod tool_files;
mod tool_hints;
mod tool_hooks;
pub mod tools;
pub mod types;
pub mod undo;

pub use agent_loop::{
    estimate_with_images, image_tokens, run_agent, run_agent_with_history, AgentRun,
};
pub use artifacts::{Artifact, ArtifactLease, ArtifactStore, PinBudget, SharedArtifacts};
pub use capability::{
    BuiltinProvider, CapabilityProvider, CapabilityRegistry, ProviderHealth, SessionContext,
    SharedTool,
};
pub use error::{AgentError, Result};
pub use fake_tool_provider::{
    FakeToolProvider, FAKE_SURFACE_CALL_ID, FAKE_SURFACE_CANVAS_ID, FAKE_SURFACE_MODEL,
    FAKE_TOOL_CALL_ID, FAKE_TOOL_CONTENT, FAKE_TOOL_MODEL, FAKE_TOOL_TARGET_PATH,
};
pub use output_meta::{Direction, OutputMeta, Range, Recovery, Truncation};
pub use pictures::within_picture_side;
pub use progress::ToolProgress;
pub use request_measure::{MessageSizes, RequestMeasure, BYTES_PER_TOKEN};
pub use tool_files::ToolFile;
pub use tool_hints::closest_names;
pub use tool_hooks::{
    claude_code_inputs, claude_code_name, BeforeTool, HookedCall, HookedResult, ToolHooks,
};
pub use types::{
    default_tool_timeout, tool_def, AgentConfig, AgentEvent, AgentTool, AgentToolResult,
    AllowAllPolicy, Concurrency, GoesOn, PermissionDecision, PermissionPolicy, SteerRefusal,
    SteeringInbox, SteeringMessage,
};
