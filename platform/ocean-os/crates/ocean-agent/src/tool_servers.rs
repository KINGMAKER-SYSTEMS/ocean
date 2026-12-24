//! The configured tool servers (MCP) of a running daemon: which there are, by
//! `ocean.toml`, and how they are doing.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use ocean_mcp::{McpServers, ServerStatus};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::config::DaemonConfig;
use crate::AgentRuntime;

/// Every tool server and its state.
#[derive(Debug, Default, Serialize)]
pub struct ToolServers {
    pub servers: Vec<ServerStatus>,
    /// Why the servers may not be those of `ocean.toml`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings_error: Option<&'static str>,
}

/// Start connecting to the servers in `config`. The values they name come from
/// the process environment, or else from `tools.env`, read anew at each attempt.
pub(crate) fn start(config_dir: &Path, config: &DaemonConfig) -> Arc<McpServers> {
    let config_dir = config_dir.to_owned();
    let servers = McpServers::new(move |name| {
        std::env::var(name)
            .ok()
            .or_else(|| crate::load_tools_env(&config_dir).remove(name))
    });
    servers.apply(config.tool_servers());
    Arc::new(servers)
}

impl AgentRuntime {
    /// Get the tool servers ready for a turn. `named` are the tools its agent asks
    /// for by name: the turn waits until their servers have ended their first
    /// attempt to connect, since an agent cannot do its work without them.
    ///
    /// Gives back the named tools that may exist although their servers have not
    /// listed any yet, so that they are not taken for typing errors.
    pub(crate) async fn prepare_tool_servers(
        &self,
        named: [Option<&[String]>; 2],
        cancel: &CancellationToken,
    ) -> BTreeSet<String> {
        self.follow_tool_server_settings();
        let Some(servers) = &self.tool_servers else {
            return BTreeSet::new();
        };
        let named: BTreeSet<&String> = named.into_iter().flatten().flatten().collect();
        let first_attempts = async {
            for tool in &named {
                servers.wait_for_server_of(tool).await;
            }
        };
        tokio::select! {
            _ = cancel.cancelled() => {}
            _ = first_attempts => {}
        }
        let unlisted = named
            .into_iter()
            .filter(|tool| servers.may_still_list(tool));
        unlisted.cloned().collect()
    }

    /// Let a changed `ocean.toml` count for the turn that starts now. A file
    /// that cannot be read, perhaps because it is being edited, changes nothing.
    pub(crate) fn follow_tool_server_settings(&self) {
        let Some(servers) = &self.tool_servers else {
            return;
        };
        match DaemonConfig::load(&self.config_dir) {
            Ok(config) => servers.apply(config.tool_servers()),
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "ocean.toml not read; keeping the tool servers as they are");
            }
        }
    }

    /// The tool servers in use and their states.
    pub fn tool_servers(&self) -> ToolServers {
        ToolServers {
            servers: self
                .tool_servers
                .as_ref()
                .map(|servers| servers.status())
                .unwrap_or_default(),
            // The error itself may quote a line that holds a secret.
            settings_error: DaemonConfig::load(&self.config_dir).err().map(|_| {
                "ocean.toml is not valid. Changes to it do not count until that is corrected."
            }),
        }
    }
}
