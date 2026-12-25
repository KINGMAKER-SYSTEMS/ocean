//! The configured MCP servers: one capability provider for all of them.
//!
//! Each server has a task of its own that connects to it, keeps its tool list
//! fresh and connects again after a loss, so a server that is slow or down
//! holds up neither the daemon nor the other servers. What the task finds out is
//! the server's [`State`], which turns, calls and the status route read.
//!
//! A server that is down keeps its tools. The tool list is part of the prompt a
//! provider caches, so it must not change because a server is away for a while.
//! A call then says why it did not run. No call that may have run is ever
//! repeated: when a connection ends during a call, the server may have done the
//! work already. Only a server that has forgotten our session says for certain
//! that it did not; see [`send`].

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use async_trait::async_trait;
use ocean_runtime::capability::{CapabilityProvider, SessionContext, SharedTool};
use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Notify};
use tokio::time::{sleep, sleep_until, timeout, timeout_at, Duration, Instant};

use crate::backoff::Backoff;
use crate::client::{McpClient, McpToolDef, McpUnavailable};
use crate::config::McpServerConfig;
use crate::login::{Logins, SignIn};
use crate::tool::{self, ToolSpec};
use crate::transport::{
    http_failure_status, turned_away, HttpTransport, SessionEnded, SignInNeeded, StdioTransport,
    Transport,
};

mod brave_search;
mod owner;
pub use brave_search::{BraveSearchError, BraveSearchHit};
use owner::SignIns;
pub use owner::{SignInPage, SignInState};

/// How long one attempt to connect may take, up to the first tool list. A
/// program started with `npx` may have to be downloaded first.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a turn waits for servers that are still starting.
const STARTING_WAIT: Duration = Duration::from_secs(10);

/// Most characters of a failure that stand in a reason.
const MAX_REASON: usize = 500;

/// Finds the value of an environment variable for a server.
type Lookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Where the secrets of the servers are.
#[derive(Clone)]
struct Secrets {
    lookup: Lookup,
    logins: Logins,
}

/// What is known about one server now.
pub(crate) struct State {
    pub(crate) status: Status,
    /// As last listed. None if it never was.
    pub(crate) tools: Option<ToolList>,
}

pub(crate) type ToolList = Arc<Vec<Arc<ToolSpec>>>;

pub(crate) enum Status {
    /// The first attempt to connect with these settings is under way.
    Starting,
    Ready(Arc<McpClient>),
    /// The server wants a login, the settings have none, and there is none from a
    /// sign-in that still counts.
    NeedsSignIn,
    Down {
        error: anyhow::Error,
        /// None if the settings have to change first.
        next_try: Option<Instant>,
    },
    Off,
}

impl State {
    fn is_settled(&self) -> bool {
        !matches!(self.status, Status::Starting)
    }

    pub(crate) fn tools(&self) -> &[Arc<ToolSpec>] {
        self.tools.as_deref().map_or(&[], Vec::as_slice)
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

/// Send a request over `client`, the connection there is now.
///
/// A server that has forgotten the session did not run the request. Its task
/// then opens one new session for all callers, whether or not they still wait,
/// and the request is sent once more over that.
pub(crate) async fn send<T, F: Future<Output = Result<T>>>(
    server: &watch::Receiver<State>,
    name: &str,
    client: Arc<McpClient>,
    deadline: Instant,
    request: impl Fn(Arc<McpClient>) -> F,
) -> Result<T> {
    let error = match request(client.clone()).await {
        Err(error) if error.is::<SessionEnded>() => error,
        result => return result,
    };
    let mut server = server.clone();
    let replaced =
        |state: &State| !matches!(&state.status, Status::Ready(now) if Arc::ptr_eq(now, &client));
    let next = match timeout_at(deadline, server.wait_for(replaced)).await {
        Ok(Ok(state)) => state.client(name).map_err(McpUnavailable)?,
        // Time is up, or the server is no longer configured like this.
        _ => return Err(error.context("this call did not run")),
    };
    request(next).await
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
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerStatus {
    pub name: String,
    /// `starting`, `ready`, `needs_sign_in`, `down` or `off`.
    pub state: Cow<'static, str>,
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
            state: Cow::Borrowed(match &state.status {
                Status::Starting => "starting",
                Status::Ready(client) if client.calls_need_sign_in() => "needs_sign_in",
                Status::Ready(_) => "ready",
                Status::NeedsSignIn => "needs_sign_in",
                Status::Down { .. } => "down",
                Status::Off => "off",
            }),
            reason: None,
            next_try_in_secs: None,
            tools: state
                .tools()
                .iter()
                .map(|t| t.remote_name.clone())
                .collect(),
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
    secrets: Secrets,
    sign_ins: SignIns,
}

impl std::fmt::Debug for McpServers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.status()).finish()
    }
}

impl McpServers {
    /// No servers yet. `lookup` finds the values of the variables they name. It
    /// is asked again at every attempt to connect, so a corrected value counts.
    pub fn new(
        lookup: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
        logins: Logins,
    ) -> Self {
        let lookup = Arc::new(lookup);
        Self {
            servers: Mutex::default(),
            secrets: Secrets { lookup, logins },
            sign_ins: SignIns::default(),
        }
    }

    /// Start to sign in to the server `name`, whether or not it has a login.
    pub async fn sign_in(&self, name: &str) -> Result<SignIn> {
        let (config, connect_again) = self.usable(name)?;
        SignIn::begin(&config, &self.secrets.logins, connect_again)
            .await
            .with_context(|| format!("cannot sign in to the tool server `{name}`"))
    }

    /// The settings of the server `name`, and how to have it connect again.
    fn usable(&self, name: &str) -> Result<(McpServerConfig, Arc<Notify>)> {
        let servers = self.servers.lock().unwrap();
        let server = servers.get(name).filter(|server| server.refused.is_none());
        let server = server.context("there is no tool server of this name in use")?;
        Ok((server.config.clone(), server.connect_again.clone()))
    }

    /// Run exactly these servers from now on. `refused` are the names of entries
    /// that cannot be used, and why: they are down until that changes. A server
    /// whose settings are the same stays as it is, and one with new settings keeps
    /// the tools they still allow until it lists them anew. A turn that is under
    /// way keeps the tools and connections it started with. A sign-in to a server
    /// that is gone, refused or elsewhere now ends without a login. Must be called
    /// inside a Tokio runtime.
    pub fn apply(&self, configs: Vec<McpServerConfig>, refused: BTreeMap<String, String>) {
        let mut servers = self.servers.lock().unwrap();
        let mut old = std::mem::take(&mut *servers);
        for config in configs {
            let name = config.name.clone();
            let server = match old.remove(&name) {
                Some(server) if server.refused.is_none() && server.config == config => server,
                old => {
                    let tools = old.and_then(|old| old.tools_under(&config));
                    Server::start(config, tools, self.secrets.clone())
                }
            };
            servers.insert(name, server);
        }
        for (name, why) in refused {
            let server = match old.remove(&name) {
                Some(server) if server.refused.as_ref() == Some(&why) => server,
                old => Server::refuse(why, old),
            };
            servers.insert(name, server);
        }
        self.sign_ins.lock().unwrap().retain(|name, attempt| {
            let server = servers.get(name);
            server.is_some_and(|server| server.takes_login_for(attempt.address()))
        });
    }

    /// Every server and its state, sorted by name.
    pub fn status(&self) -> Vec<ServerStatus> {
        let servers = self.servers.lock().unwrap();
        servers
            .iter()
            .map(|(name, server)| ServerStatus::new(name, &server.state.borrow()))
            .collect()
    }

    /// Wait up to 10 seconds for the servers that are still starting.
    pub async fn wait_for_start(&self) {
        let servers: Vec<_> = {
            let servers = self.servers.lock().unwrap();
            servers.values().map(|s| s.state.clone()).collect()
        };
        let deadline = Instant::now() + STARTING_WAIT;
        for mut server in servers {
            let _ = timeout_at(deadline, server.wait_for(State::is_settled)).await;
        }
    }

    /// Wait until the server that `tool` belongs to has ended its first attempt
    /// to connect.
    pub async fn wait_for_server_of(&self, tool: &str) {
        let state = tool::split_name(tool).and_then(|(server, _)| self.state(server));
        if let Some(mut state) = state {
            let _ = state.wait_for(State::is_settled).await;
        }
    }

    /// Whether `tool` may exist although it is not offered, because its server
    /// has not listed any tools yet.
    pub fn may_still_list(&self, tool: &str) -> bool {
        let Some((server, tool)) = tool::split_name(tool) else {
            return false;
        };
        let servers = self.servers.lock().unwrap();
        servers.get(server).is_some_and(|server| {
            let state = server.state.borrow();
            let open = state.tools.is_none() && !matches!(state.status, Status::Off);
            open && server.config.admits(tool)
        })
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

    /// What the servers are known to offer now; see [`Self::wait_for_start`].
    async fn tools(&self, _ctx: &SessionContext) -> Vec<SharedTool> {
        let servers = self.servers.lock().unwrap();
        servers
            .values()
            .flat_map(|s| tool::tools(&s.state))
            .collect()
    }
}

/// One configured server. Its task and its connection end when nobody looks at
/// `state` any more: neither this nor a turn that still has the tools.
struct Server {
    /// Of a refused entry, the last settings that could be used.
    config: McpServerConfig,
    /// Why the entry cannot be used.
    refused: Option<String>,
    /// Connect again now: the login has changed, or the owner asks.
    connect_again: Arc<Notify>,
    state: watch::Receiver<State>,
}

impl Server {
    /// A server whose entry cannot be used. It keeps the tools it had.
    fn refuse(why: String, old: Option<Self>) -> Self {
        let tools = old
            .as_ref()
            .and_then(|old| old.state.borrow().tools.clone());
        let status = Status::Down {
            error: anyhow::anyhow!("{why}"),
            next_try: None,
        };
        let (_, state) = watch::channel(State { status, tools });
        Self {
            config: old.map(|old| old.config).unwrap_or_default(),
            refused: Some(why),
            connect_again: Arc::default(),
            state,
        }
    }

    /// Whether a login for `address` is one for this server.
    fn takes_login_for(&self, address: &str) -> bool {
        self.refused.is_none() && !self.config.has_login() && self.config.address() == Some(address)
    }

    /// The tools this server is known to have, as far as `config` allows them.
    /// None if `config` turns it off or means another server.
    fn tools_under(&self, config: &McpServerConfig) -> Option<ToolList> {
        if !config.enabled || config.target() != self.config.target() {
            return None;
        }
        let tools = self.state.borrow().tools.clone()?;
        let allowed = tools.iter().filter(|tool| config.admits(&tool.remote_name));
        let limited = allowed.map(|tool| Arc::new(tool.with_limit(config.call_limit())));
        Some(Arc::new(limited.collect()))
    }

    fn start(config: McpServerConfig, tools: Option<ToolList>, secrets: Secrets) -> Self {
        let status = if config.enabled {
            Status::Starting
        } else {
            Status::Off
        };
        let (tell, state) = watch::channel(State { status, tools });
        let connect_again = Arc::new(Notify::new());
        if config.enabled {
            let (config, connect_again) = (config.clone(), connect_again.clone());
            tokio::spawn(async move {
                tokio::select! {
                    _ = tell.closed() => {}
                    _ = keep_connected(&config, &secrets, &connect_again, &tell) => {}
                }
            });
        }
        Self {
            config,
            refused: None,
            connect_again,
            state,
        }
    }
}

/// Connect to a server, and again whenever the connection is lost, without end.
async fn keep_connected(
    config: &McpServerConfig,
    secrets: &Secrets,
    connect_again: &Notify,
    state: &watch::Sender<State>,
) {
    let server = &config.name;
    let mut backoff = Backoff::default();
    loop {
        let mut held = Duration::ZERO;
        let error = match connect(config, secrets).await {
            Ok((client, tools)) => {
                tracing::info!(%server, tools = tools.len(), "MCP server ready");
                let since = Instant::now();
                state.send_replace(State {
                    status: Status::Ready(client.clone()),
                    tools: Some(tools),
                });
                let lost = tokio::select! {
                    lost = watch_connection(config, client, state) => lost,
                    // Perhaps as somebody else, for whom there are other tools.
                    _ = connect_again.notified() => None,
                };
                let Some(error) = lost else {
                    // The server is there, perhaps started anew, and calls may be
                    // waiting. Each of them brings us here twice at most.
                    tracing::info!(%server, "opening a new session with the MCP server");
                    backoff = Backoff::default();
                    continue;
                };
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
        let status = if error.is::<SignInNeeded>() {
            Status::NeedsSignIn
        } else {
            Status::Down {
                error: match http_failure_status(&error) {
                    Some(401) => error.context("login rejected"),
                    _ => error,
                },
                next_try: Some(Instant::now() + pause),
            }
        };
        state.send_modify(|state| state.status = status);
        tokio::select! {
            _ = sleep(pause) => {}
            _ = connect_again.notified() => {
                backoff = Backoff::default();
                state.send_modify(|state| state.status = Status::Starting);
            }
        }
    }
}

async fn connect(
    config: &McpServerConfig,
    secrets: &Secrets,
) -> Result<(Arc<McpClient>, ToolList)> {
    let lookup = &secrets.lookup;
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
                let login = if config.has_login() {
                    None
                } else {
                    secrets.logins.find(address)?
                };
                let follow_redirects = !config.web_search;
                Box::new(HttpTransport::open(
                    address,
                    headers,
                    login,
                    follow_redirects,
                )?)
            }
            None => {
                let command = config.command.as_deref().unwrap_or_default();
                Box::new(StdioTransport::spawn(command, &config.args, &env)?)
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

fn offered(config: &McpServerConfig, mut defs: Vec<McpToolDef>) -> ToolList {
    defs.retain(|def| config.admits(&def.name));
    tool::specs(&config.name, defs, config.call_limit())
}

/// Keep the tool list of a connection fresh until the connection is lost. No
/// error if the server is there but turned a call away because it has forgotten
/// the session.
///
/// A server that fails to list its tools but answers, or is slow to, is not
/// lost: calls may be running on this connection. It is asked again later and
/// keeps its previous list until then.
async fn watch_connection(
    config: &McpServerConfig,
    client: Arc<McpClient>,
    state: &watch::Sender<State>,
) -> Option<anyhow::Error> {
    let changed = client.tools_changed_signal();
    let mut backoff = Backoff::default();
    let mut again = None;
    loop {
        tokio::select! {
            biased;
            reason = client.closed() => return Some(McpUnavailable(reason).into()),
            _ = client.session_ended() => return None,
            _ = changed.notified() => {}
            _ = sleep_until(again.unwrap_or_else(Instant::now)), if again.is_some() => {}
        }
        match client.list_tools().await {
            Ok(defs) => {
                backoff = Backoff::default();
                again = None;
                let tools = offered(config, defs);
                tracing::info!(server = %config.name, tools = tools.len(), "MCP tool list refreshed");
                state.send_modify(|state| state.tools = Some(tools));
            }
            Err(error) if turned_away(&error) => return Some(error),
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
