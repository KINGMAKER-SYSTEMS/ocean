//! `ocean-mcp` — Ocean as an MCP **client**.
//!
//! The separate `ocean-mcp` executable is a thin stdio server for the local
//! daemon; it does not move daemon authority into this library.
//!
//! Connects to external [Model Context Protocol](https://modelcontextprotocol.io)
//! servers and exposes their tools to the Ocean agent through the runtime's
//! [`CapabilityProvider`](ocean_runtime::capability::CapabilityProvider) seam.
//! This is how the keys in `tools.env` (Brave, Slack, Linear, …) become agent
//! tools — as MCP servers, not hardcoded native Rust tools.
//!
//! Dependency direction is one-way: this crate depends on `ocean-runtime` for
//! the trait it implements. `ocean-runtime` must never depend back on it.
//!
//! Layout:
//! - [`jsonrpc`] — JSON-RPC 2.0 message types
//! - [`transport`] — the [`Transport`](transport::Transport) trait + stdio and
//!   streamable-HTTP impls
//! - [`client`] — [`McpClient`](client::McpClient): lifecycle, discovery, calls
//! - [`result`] — [`McpCallResult`](result::McpCallResult): what a call returned
//! - [`config`] — [`McpServerConfig`](config::McpServerConfig) for `[[mcp.server]]`
//! - [`servers`] — [`McpServers`](servers::McpServers): the configured servers,
//!   their connections and their state, as one capability provider
//! - [`login`] — the sign-in to a server in the browser, and the saved logins
//! - [`project`] — a server that a project brings along, for one turn

mod backoff;
pub mod client;
pub mod config;
pub mod jsonrpc;
pub mod login;
pub mod project;
pub mod result;
pub mod servers;
mod tool;
pub mod transport;

pub use client::{McpClient, McpToolDef, PROTOCOL_VERSION};
pub use config::{is_server_name, McpServerConfig, McpTransportKind};
pub use login::{finish_login_renewals, Logins};
pub use result::McpCallResult;
pub use servers::{McpServers, ServerStatus, SignInPage, SignInState};
pub use transport::{HttpTransport, McpTransportError, StdioTransport, Transport};
