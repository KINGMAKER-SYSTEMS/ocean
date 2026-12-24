//! The configured MCP servers: one capability provider for all of them.
//!
//! Each server has a task of its own that connects to it, keeps its tool list
//! fresh and connects again after a loss, so a server that is slow or down
//! holds up neither the daemon nor the other servers. What the task finds out is
//! the server's [`State`], which turns, calls and the status route read.
//!
//! A server that is down keeps its tools. The tool list is part of the prompt a
//! provider caches, so it must not change because a server is away for a while.
//! A call then says why it did not run. No call is ever repeated: when a
//! connection ends during a call, the server may have done the work already.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use async_trait::async_trait;
use ocean_runtime::capability::{CapabilityProvider, SessionContext, SharedTool};
use serde::Serialize;
use tokio::sync::watch;
use tokio::task::AbortHandle;
use tokio::time::{sleep, sleep_until, timeout, timeout_at, Duration, Instant};

use crate::backoff::Backoff;
use crate::client::{McpClient, McpUnavailable};
use crate::config::McpServerConfig;
use crate::tool::{self, ToolSpec};
use crate::transport::{
    http_failure_status, turned_away, HttpTransport, StdioTransport, Transport,
};

mod brave_search;
pub use brave_search::{BraveSearchError, BraveSearchHit};

/// How long one attempt to connect may take, up to the first tool list. A
/// program started with `npx` may have to be downloaded first.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a turn waits for servers that are still starting.
const STARTING_WAIT: Duration = Duration::from_secs(5);

/// Most characters of a failure that stand in a reason.
const MAX_REASON: usize = 500;

/// Finds the value of an environment variable for a server.
type Lookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// What is known about one server now.
pub(crate) struct State {
    pub(crate) status: Status,
    /// As last listed.
    pub(crate) tools: Arc<Vec<Arc<ToolSpec>>>,
}

pub(crate) enum Status {
    /// The first attempt to connect is under way.
    Starting,
    Ready(Arc<McpClient>),
    /// The server wants a login and none is configured.
    NeedsSignIn,
    Down {
        error: anyhow::Error,
        /// None if the settings have to change first.
        next_try: Option<Instant>,
    },
    Off,
}

impl State {
    fn new(status: Status) -> Self {
        Self {
            status,
            tools: Arc::default(),
        }
    }

    fn is_settled(&self) -> bool {
        !matches!(self.status, Status::Starting)
    }

    /// The connection a call to `server` can use, or what to tell the model.
    pub(crate) fn client(&self, server: &str) -> Result<Arc<McpClient>, String> {
        let why = match &self.status {
            Status::Ready(client) => return Ok(client.clone()),
            Status::Starting => "is still starting".into(),
            Status::NeedsSignIn => "needs a sign-in".into(),
            Status::Off => "is turned off".into(),
            Status::Down { error, next_try } => {
                let again = match next_try.map(seconds_until) {
                    None => "Its settings have to be corrected.".into(),
                    Some(0) => "Ocean is trying again now.".into(),
                    Some(seconds) => format!("Ocean tries again in {seconds} s."),
                };
                // Quoted, since the server may have written part of it.
                format!("is down. {again} The error was {:?}", reason(error))
            }
        };
        Err(format!(
            "This call did not run: the tool server `{server}` {why}"
        ))
    }
}

fn seconds_until(time: Instant) -> u64 {
    let left = time.saturating_duration_since(Instant::now());
    left.as_secs_f64().ceil() as u64
}

/// The whole error on one line. A server may have written part of it.
fn reason(error: &anyhow::Error) -> String {
    let text = format!("{error:#}");
    let printable = text.chars().map(|c| if c.is_control() { ' ' } else { c });
    printable.take(MAX_REASON).collect()
}

/// One server as the owner sees it.
#[derive(Clone, Debug, Serialize)]
pub struct ServerStatus {
    pub name: String,
    /// `starting`, `ready`, `needs_sign_in`, `down` or `off`.
    pub state: &'static str,
    /// Why it is down.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Absent if only a change of the settings can help.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_try_in_secs: Option<u64>,
    /// The tools it offers, by the names it gave them.
    pub tools: Vec<String>,
}

impl ServerStatus {
    fn new(name: &str, state: &State) -> Self {
        let mut status = Self {
            name: name.to_string(),
            state: match &state.status {
                Status::Starting => "starting",
                Status::Ready(_) => "ready",
                Status::NeedsSignIn => "needs_sign_in",
                Status::Down { .. } => "down",
                Status::Off => "off",
            },
            reason: None,
            next_try_in_secs: None,
            tools: state.tools.iter().map(|t| t.remote_name.clone()).collect(),
        };
        if let Status::Down { error, next_try } = &state.status {
            status.reason = Some(reason(error));
            status.next_try_in_secs = next_try.map(seconds_until);
        }
        status
    }
}

/// All configured servers, sorted by name.
pub struct McpServers {
    servers: Mutex<BTreeMap<String, Server>>,
    lookup: Lookup,
}

impl std::fmt::Debug for McpServers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.status()).finish()
    }
}

impl McpServers {
    /// No servers yet. `lookup` finds the values of the variables they name. It
    /// is asked again at every attempt to connect, so a corrected value counts.
    pub fn new(lookup: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> Self {
        Self {
            servers: Mutex::default(),
            lookup: Arc::new(lookup),
        }
    }

    /// Run exactly these servers from now on. One whose settings are the same
    /// stays as it is. A turn that is under way keeps the tools and connections
    /// it started with. Must be called inside a Tokio runtime.
    pub fn apply(&self, configs: Vec<McpServerConfig>) {
        let mut wanted = BTreeMap::new();
        for config in configs {
            let problem = if wanted.contains_key(&config.name) {
                Some("more than one tool server has this name".to_string())
            } else if config.enabled {
                config.problem()
            } else {
                None
            };
            wanted.insert(config.name.clone(), (config, problem));
        }
        let mut servers = self.servers.lock().unwrap();
        let mut old = std::mem::take(&mut *servers);
        for (name, (config, problem)) in wanted {
            let server = match old.remove(&name) {
                Some(server) if server.config == config && server.problem == problem => server,
                _ => Server::start(config, problem, self.lookup.clone()),
            };
            servers.insert(name, server);
        }
    }

    /// Every server and its state, sorted by name.
    pub fn status(&self) -> Vec<ServerStatus> {
        let servers = self.servers.lock().unwrap();
        servers
            .iter()
            .map(|(name, server)| ServerStatus::new(name, &server.state.borrow()))
            .collect()
    }

    fn state(&self, server: &str) -> Option<watch::Receiver<State>> {
        let servers = self.servers.lock().unwrap();
        servers.get(server).map(|server| server.state.clone())
    }
}

#[async_trait]
impl CapabilityProvider for McpServers {
    fn id(&self) -> &str {
        "mcp"
    }

    async fn tools(&self, _ctx: &SessionContext) -> Vec<SharedTool> {
        let servers: Vec<_> = {
            let servers = self.servers.lock().unwrap();
            servers.values().map(|s| s.state.clone()).collect()
        };
        let deadline = Instant::now() + STARTING_WAIT;
        let mut tools = Vec::new();
        for mut server in servers {
            let _ = timeout_at(deadline, server.wait_for(State::is_settled)).await;
            tools.extend(tool::tools(&server));
        }
        tools
    }
}

/// One configured server. Dropping it ends its task; its connection ends with
/// the last turn that uses it.
struct Server {
    config: McpServerConfig,
    /// Why these settings cannot be used.
    problem: Option<String>,
    state: watch::Receiver<State>,
    task: Option<AbortHandle>,
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

impl Server {
    fn start(config: McpServerConfig, problem: Option<String>, lookup: Lookup) -> Self {
        let status = match &problem {
            Some(problem) => {
                tracing::error!(server = %config.name, %problem, "MCP server refused");
                Status::Down {
                    error: anyhow::anyhow!("{problem}"),
                    next_try: None,
                }
            }
            None if config.enabled => Status::Starting,
            None => Status::Off,
        };
        let connect = matches!(status, Status::Starting);
        let (tell, state) = watch::channel(State::new(status));
        let task = connect
            .then(|| tokio::spawn(keep_connected(config.clone(), lookup, tell)).abort_handle());
        Self {
            config,
            problem,
            state,
            task,
        }
    }
}

/// Connect to a server, and again whenever the connection is lost, for as long
/// as the server is configured.
async fn keep_connected(config: McpServerConfig, lookup: Lookup, state: watch::Sender<State>) {
    let server = &config.name;
    let mut backoff = Backoff::default();
    loop {
        let mut held = Duration::ZERO;
        let error = match connect(&config, &lookup).await {
            Ok((client, tools)) => {
                tracing::info!(%server, tools = tools.len(), "MCP server ready");
                let since = Instant::now();
                state.send_replace(State {
                    status: Status::Ready(client.clone()),
                    tools,
                });
                let error = watch_connection(&config, client, &state).await;
                held = since.elapsed();
                error
            }
            Err(error) => error,
        };
        let pause = backoff.next(held);
        tracing::warn!(
            %server,
            error = %reason(&error),
            next_try_in_secs = pause.as_secs(),
            "MCP server is down"
        );
        let refused = http_failure_status(&error) == Some(401);
        let status = if refused && config.headers.is_empty() {
            Status::NeedsSignIn
        } else {
            Status::Down {
                error: if refused {
                    error.context("login rejected")
                } else {
                    error
                },
                next_try: Some(Instant::now() + pause),
            }
        };
        state.send_modify(|state| state.status = status);
        sleep(pause).await;
    }
}

async fn connect(
    config: &McpServerConfig,
    lookup: &Lookup,
) -> Result<(Arc<McpClient>, Arc<Vec<Arc<ToolSpec>>>)> {
    let (env, missing) = config.resolve_env(|name| lookup(name));
    if !missing.is_empty() {
        tracing::warn!(
            server = %config.name,
            ?missing,
            "variables of this MCP server have no value; starting without them"
        );
    }
    let connected = async {
        let transport: Box<dyn Transport + Send> = match config.address() {
            Some(address) => {
                let headers = config.resolve_headers(|name| lookup(name))?;
                Box::new(HttpTransport::open(address, headers, !config.web_search)?)
            }
            None => {
                let command = config.command.as_deref().unwrap_or_default();
                Box::new(
                    StdioTransport::spawn(command, &config.args, &env)
                        .context(McpUnavailable("the program could not be started".into()))?,
                )
            }
        };
        let client = Arc::new(McpClient::new(transport));
        let defs = timeout(CONNECT_TIMEOUT, client.discover())
            .await
            .map_err(|_| {
                McpUnavailable(format!(
                    "no tool list within {} seconds",
                    CONNECT_TIMEOUT.as_secs()
                ))
            })??;
        Ok((client, offered(config, defs)))
    };
    connected.await.map_err(|error: anyhow::Error| {
        if missing.is_empty() {
            return error;
        }
        // Most likely the cause, whatever the server made of it.
        anyhow::anyhow!("{} has no value; {error:#}", missing.join(", "))
    })
}

fn offered(
    config: &McpServerConfig,
    mut defs: Vec<crate::client::McpToolDef>,
) -> Arc<Vec<Arc<ToolSpec>>> {
    defs.retain(|def| config.admits(&def.name));
    let limit = config
        .timeout_secs
        .map(|secs| Duration::from_secs(secs.get().into()));
    tool::specs(&config.name, defs, limit)
}

/// Keep the tool list of a connection fresh until the connection is lost.
///
/// A server that fails to list its tools but answers, or is slow to, is not
/// lost: calls may be running on this connection. It is asked again later and
/// keeps its previous list until then.
async fn watch_connection(
    config: &McpServerConfig,
    client: Arc<McpClient>,
    state: &watch::Sender<State>,
) -> anyhow::Error {
    let changed = client.tools_changed_signal();
    let mut backoff = Backoff::default();
    let mut again = None;
    loop {
        tokio::select! {
            biased;
            reason = client.closed() => return McpUnavailable(reason).into(),
            _ = changed.notified() => {}
            _ = sleep_until(again.unwrap_or_else(Instant::now)), if again.is_some() => {}
        }
        match client.list_tools().await {
            Ok(defs) => {
                backoff = Backoff::default();
                again = None;
                let tools = offered(config, defs);
                tracing::info!(server = %config.name, tools = tools.len(), "MCP tool list refreshed");
                state.send_modify(|state| state.tools = tools);
            }
            Err(error) if turned_away(&error) => return error,
            Err(error) => {
                let pause = backoff.next(Duration::ZERO);
                again = Some(Instant::now() + pause);
                tracing::warn!(
                    server = %config.name,
                    error = %reason(&error),
                    next_try_in_secs = pause.as_secs(),
                    "MCP tool list not refreshed; keeping the previous one"
                );
            }
        }
    }
}
