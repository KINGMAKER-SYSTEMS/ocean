//! The configured tool servers (MCP) of a running daemon: which there are, by
//! `ocean.toml`, and how they are doing.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use ocean_mcp::{Logins, McpServers, ServerStatus};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::config::WebSearchConfig;
use crate::{AgentRuntime, Settings, SettingsProblem};

/// Every tool server and its state.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ToolServers {
    pub servers: Vec<ServerStatus>,
    /// Why they may not be those of `ocean.toml`, as the last turn found it.
    pub settings_problems: Vec<SettingsProblem>,
}

/// The tool servers of a running daemon and the settings they follow.
#[derive(Debug)]
pub(crate) struct ConfiguredServers {
    config_dir: PathBuf,
    state_dir: Option<PathBuf>,
    /// That of the start, like the search tool itself.
    web_search: Option<WebSearchConfig>,
    servers: Arc<McpServers>,
    problems: Mutex<Vec<SettingsProblem>>,
}

impl ConfiguredServers {
    /// Start connecting. The values the servers name come from the process
    /// environment, or else from `tools.env`, read anew at each attempt.
    pub(crate) fn start(config_dir: &Path, settings: &Settings) -> Self {
        let env_dir = config_dir.to_owned();
        let lookup = move |name: &str| {
            let given = std::env::var(name).ok();
            given.or_else(|| crate::load_tools_env(&env_dir).remove(name))
        };
        let servers = McpServers::new(lookup, Logins::in_dir(config_dir));
        let configured = Self {
            config_dir: config_dir.to_owned(),
            state_dir: settings.state_dir.clone(),
            web_search: settings.config.web_search.clone(),
            servers: Arc::new(servers),
            problems: Mutex::new(problems_of(settings)),
        };
        configured.apply(settings);
        configured
    }

    pub(crate) fn provider(&self) -> Arc<McpServers> {
        self.servers.clone()
    }

    fn apply(&self, settings: &Settings) {
        let mcp = &settings.config.mcp;
        let searches = self.web_search.iter().flat_map(|search| &search.providers);
        let recipients: HashSet<_> = searches.map(|provider| provider.server.as_str()).collect();
        let mut servers = mcp.server.clone();
        for server in &mut servers {
            server.web_search = recipients.contains(server.name.as_str());
        }
        self.servers.apply(servers, mcp.refused.clone());
    }

    /// Let a changed `ocean.toml` count for the turn that starts now. A file
    /// that is not TOML, perhaps because it is being edited, changes nothing.
    /// Any other becomes the last good copy, so that a restart with a broken file
    /// does not bring back what the owner has taken out.
    pub(crate) fn follow(&self) {
        // Not under the lock: `/health` takes it and must not wait for a disk.
        let settings = Settings::load_and_keep(&self.config_dir, self.state_dir.as_deref());
        let mut problems = self.problems.lock().unwrap_or_else(PoisonError::into_inner);
        let now = match settings.broken() {
            None => {
                self.apply(&settings);
                problems_of(&settings)
            }
            Some(broken) => {
                let entries = problems.iter().filter(|p| p.is_about_tool_servers());
                let broken = SettingsProblem {
                    reason: "cannot be read, so changes of the tool servers do not count yet"
                        .into(),
                    refuses_turns: false,
                    ..broken.clone()
                };
                entries.cloned().chain([broken]).collect()
            }
        };
        for problem in now.iter().filter(|problem| !problems.contains(problem)) {
            tracing::warn!(%problem, "a tool server setting in ocean.toml is not in effect");
        }
        *problems = now;
    }

    fn problems(&self) -> Vec<SettingsProblem> {
        let problems = self.problems.lock();
        problems.unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// What is wrong with the list of servers, or with the whole file.
fn problems_of(settings: &Settings) -> Vec<SettingsProblem> {
    let entries = settings.problems.iter();
    let entries = entries.filter(|problem| problem.is_about_tool_servers());
    settings
        .broken()
        .into_iter()
        .chain(entries)
        .cloned()
        .collect()
}

/// Those of the variables that have no value in `tools.env`.
pub fn without_value<'a>(config_dir: &Path, mut variables: Vec<&'a str>) -> Vec<&'a str> {
    let values = crate::load_tools_env(config_dir);
    variables.retain(|name| values.get(*name).is_none_or(String::is_empty));
    variables
}

impl AgentRuntime {
    /// Get the tool servers ready for a turn, unless `cancel` stops it. `named`
    /// are the tools its agent asks for by name: the turn waits until their
    /// servers have ended their first attempt to connect, since an agent cannot do
    /// its work without them. It waits up to 10 seconds for the others.
    ///
    /// Gives back the named tools that may exist although their servers have not
    /// listed any yet, so that they are not taken for typing errors.
    pub(crate) async fn prepare_tool_servers(
        &self,
        named: [Option<&[String]>; 2],
        cancel: &CancellationToken,
    ) -> BTreeSet<String> {
        let Some(configured) = &self.tool_servers else {
            return BTreeSet::new();
        };
        configured.follow();
        let servers = &configured.servers;
        let named: BTreeSet<&String> = named.into_iter().flatten().flatten().collect();
        let first_attempts = async {
            servers.wait_for_start().await;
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

    /// The tool servers after a look at `ocean.toml`, for what the owner asks of
    /// them. None if this runtime connects to none.
    pub fn current_tool_servers(&self) -> Option<Arc<McpServers>> {
        let configured = self.tool_servers.as_ref()?;
        configured.follow();
        Some(configured.provider())
    }

    /// The tool servers in use and their states.
    pub fn tool_servers(&self) -> ToolServers {
        self.tool_servers
            .as_ref()
            .map(|configured| ToolServers {
                servers: configured.servers.status(),
                settings_problems: configured.problems(),
            })
            .unwrap_or_default()
    }

    /// What of `ocean.toml` is not in effect. The tool servers and the hooks follow
    /// the file, and everything else is as it was at the start.
    pub fn settings_problems(&self) -> Vec<SettingsProblem> {
        let mut problems = self.settings.problems.clone();
        let hooks = self.turn_hooks.problems();
        // Whether turns start depends on the file as it is now.
        problems.retain(|problem| !problem.is_about_hooks() || hooks.contains(problem));
        for problem in &mut problems {
            problem.refuses_turns &= hooks.contains(problem);
        }
        for problem in hooks {
            let new = problem.is_about_hooks() || problem.refuses_turns;
            if new && !problems.contains(&problem) {
                problems.push(problem);
            }
        }
        if let Some(configured) = &self.tool_servers {
            problems.retain(|problem| !problem.is_about_tool_servers());
            let now = configured.problems().into_iter();
            problems.extend(now.filter(SettingsProblem::is_about_tool_servers));
        }
        problems
    }
}
