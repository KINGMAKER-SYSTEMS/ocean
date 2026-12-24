//! `McpProvider` — adapts one MCP server connection to the runtime's
//! [`CapabilityProvider`] seam. Its tools are exposed to the agent namespaced
//! `mcp__<server>__<tool>`, so a server can never collide with a built-in and
//! two servers can't collide with each other.
//!
//! Discovery happens once, at construction (`connect`), with a timeout and
//! non-fatally: a server that fails to start or list its tools yields an empty
//! provider that simply contributes nothing — it never blocks daemon startup or
//! a turn. After connect, `tools()` serves the cached snapshot; calls go back
//! to the live server through a `Mutex`-guarded client.

use std::future::Future;
use std::sync::Arc;

use anyhow::Context;
use async_trait::async_trait;
use ocean_runtime::capability::{CapabilityProvider, ProviderHealth, SessionContext, SharedTool};
use ocean_runtime::types::{default_tool_timeout, AgentTool, AgentToolResult};
use serde_json::Value;
use tokio::sync::RwLock;
use tokio::time::Duration;

use crate::client::{bounded_error, McpClient, McpToolDef, McpUnavailable};
use crate::config::{McpServerConfig, McpTransportKind};
use crate::transport::{HttpTransport, StdioTransport};

mod brave_search;
pub use brave_search::{BraveSearchError, BraveSearchHit};

/// Separator between the server name and the remote tool name in the namespaced
/// id exposed to the agent. Double underscore matches the convention used by
/// other MCP hosts and is unlikely to appear in a built-in tool name.
const NS: &str = "__";

/// The cached tool list, behind an async lock and an `Arc` so it can be swapped
/// atomically when the server announces `tools/list_changed`. Readers clone the
/// inner `Arc` under a short read lock; the watcher swaps the whole `Arc` under
/// a write lock — so an in-flight `tools()` call never observes a partial list.
type ToolCache = Arc<RwLock<Arc<Vec<Arc<McpTool>>>>>;

/// A provider backed by a single MCP server.
pub struct McpProvider {
    id: String,
    /// Cached, namespaced tools. Seeded at connect time and atomically swapped
    /// by the background watcher on `tools/list_changed` (OCEAN-32). Empty if
    /// the server failed to start (provider stays registered but contributes
    /// nothing).
    tools: ToolCache,
    health: ProviderHealth,
    search_connection_error: BraveSearchError,
}

/// A turn owns this lease independently of any outstanding tool references.
pub struct ProjectConnection {
    stop: tokio::sync::oneshot::Sender<()>,
    io: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl ProjectConnection {
    pub async fn close(self) -> anyhow::Result<()> {
        drop(self.stop);
        self.io.await?
    }
}

impl McpProvider {
    /// Connect to a configured server, run the handshake, and discover its
    /// tools — all bounded by `connect_timeout`. Never returns `Err` for a
    /// server-side failure: a broken server produces a healthy-typed but empty
    /// provider with `ProviderHealth::Unavailable`, logged at warn. Returns
    /// `Err` only for a genuinely unusable *config* (e.g. missing command).
    pub async fn connect<F>(
        cfg: &McpServerConfig,
        env_lookup: F,
        connect_timeout: Duration,
    ) -> anyhow::Result<Self>
    where
        F: FnMut(&str) -> Option<String>,
    {
        Self::connect_with_redirects(cfg, env_lookup, connect_timeout, true).await
    }

    /// Connect a configured search recipient without forwarding HTTP requests
    /// to redirect destinations outside that configuration.
    pub async fn connect_for_web_search<F>(
        cfg: &McpServerConfig,
        env_lookup: F,
        connect_timeout: Duration,
    ) -> anyhow::Result<Self>
    where
        F: FnMut(&str) -> Option<String>,
    {
        Self::connect_with_redirects(cfg, env_lookup, connect_timeout, false).await
    }

    async fn connect_with_redirects<F>(
        cfg: &McpServerConfig,
        env_lookup: F,
        connect_timeout: Duration,
        allow_redirects: bool,
    ) -> anyhow::Result<Self>
    where
        F: FnMut(&str) -> Option<String>,
    {
        let id = format!("mcp:{}", cfg.name);

        if !cfg.enabled {
            tracing::info!(server = %cfg.name, "MCP server disabled; skipping");
            return Ok(Self::empty(id, BraveSearchError::Rejected));
        }

        let limit = cfg
            .timeout_secs
            .map(|secs| Duration::from_secs(secs.get().into()));

        if cfg.transport == McpTransportKind::Http {
            // Streamable-HTTP transport (OCEAN-166). The endpoint URL is carried
            // in `command` for HTTP servers. Construct the transport (fails fast
            // with a typed error on a bad/empty URL, OCEAN-47), then run the SAME
            // handshake + discovery the stdio path does — so an HTTP MCP server
            // actually contributes its tools instead of silently yielding none.
            let endpoint = cfg.command.clone().unwrap_or_default();
            let transport =
                match HttpTransport::connect_with_redirects(&endpoint, allow_redirects).await {
                    Ok(t) => t,
                    Err(e) => {
                        tracing::error!(
                            server = %cfg.name,
                            endpoint = %endpoint,
                            error = %e,
                            "MCP HTTP endpoint is invalid; contributing no tools"
                        );
                        return Ok(Self::empty(id, BraveSearchError::Rejected));
                    }
                };

            // Best-effort, exactly like stdio: a server that fails to handshake
            // or list tools folds into an empty, Unavailable provider rather than
            // blocking startup.
            match Self::handshake(&cfg.name, Box::new(transport), connect_timeout).await {
                Ok((client, defs)) => {
                    let tools = build_tools(&cfg.name, defs, &client, limit);
                    tracing::info!(
                        server = %cfg.name,
                        endpoint = %endpoint,
                        tools = tools.len(),
                        "MCP HTTP server ready"
                    );
                    let health = if tools.is_empty() {
                        ProviderHealth::Degraded
                    } else {
                        ProviderHealth::Ready
                    };
                    let cache: ToolCache = Arc::new(RwLock::new(Arc::new(tools)));
                    let signal = client.tools_changed_signal();
                    spawn_tools_changed_watcher(
                        cfg.name.clone(),
                        client,
                        cache.clone(),
                        signal,
                        limit,
                    );
                    return Ok(Self {
                        id,
                        tools: cache,
                        health,
                        search_connection_error: BraveSearchError::Unavailable,
                    });
                }
                Err(e) => {
                    tracing::warn!(
                        server = %cfg.name,
                        endpoint = %endpoint,
                        error = %format!("{e:#}"),
                        "MCP HTTP server unavailable; contributing no tools"
                    );
                    return Ok(Self::empty(id, brave_search::classify_mcp_error(&e)));
                }
            }
        }

        let command = match &cfg.command {
            Some(c) => c.clone(),
            None => anyhow::bail!(
                "MCP server `{}` has stdio transport but no command",
                cfg.name
            ),
        };

        // Resolve declared secrets by name. Missing ones are a warning; we log
        // only the NAMES, never values.
        let (env, missing) = cfg.resolve_env(env_lookup);
        if !missing.is_empty() {
            tracing::warn!(
                server = %cfg.name,
                missing = ?missing,
                "MCP server is missing required env vars; starting without them"
            );
        }

        // Everything below is best-effort; fold failures into an empty provider.
        match Self::connect_inner(&cfg.name, &command, &cfg.args, &env, connect_timeout).await {
            Ok((client, defs)) => {
                let tools = build_tools(&cfg.name, defs, &client, limit);
                tracing::info!(server = %cfg.name, tools = tools.len(), "MCP server ready");
                // A server that started cleanly but advertises no tools is
                // reachable-but-useless: Degraded, not Ready.
                let health = if tools.is_empty() {
                    ProviderHealth::Degraded
                } else {
                    ProviderHealth::Ready
                };
                let cache: ToolCache = Arc::new(RwLock::new(Arc::new(tools)));
                // Watch for tools/list_changed and refresh the cache in the
                // background (OCEAN-32).
                let signal = client.tools_changed_signal();
                spawn_tools_changed_watcher(cfg.name.clone(), client, cache.clone(), signal, limit);
                Ok(Self {
                    id,
                    tools: cache,
                    health,
                    search_connection_error: BraveSearchError::Unavailable,
                })
            }
            Err(e) => {
                tracing::warn!(server = %cfg.name, error = %format!("{e:#}"), "MCP server unavailable; contributing no tools");
                let failure = if missing.is_empty() {
                    brave_search::classify_mcp_error(&e)
                } else {
                    BraveSearchError::Rejected
                };
                Ok(Self::empty(id, failure))
            }
        }
    }

    /// Connect a prevalidated project launch. Discovery is a fixed turn-local
    /// snapshot, and the lease shuts down I/O even if tools retain the client.
    pub async fn connect_project(
        name: &str,
        command: &str,
        args: &[String],
        env: &[(String, String)],
        root: &std::path::Path,
        timeout: Duration,
        cancelled: impl Future<Output = ()> + Send + 'static,
    ) -> anyhow::Result<(Vec<SharedTool>, ProjectConnection)> {
        let mut cancelled = Box::pin(cancelled);
        use futures_util::FutureExt;
        anyhow::ensure!(
            cancelled.as_mut().now_or_never().is_none(),
            "project MCP cancelled"
        );
        anyhow::ensure!(
            std::path::Path::new(command).is_absolute(),
            "project MCP requires an absolute command"
        );
        let transport = StdioTransport::spawn_with_scope(command, args, env, Some(root))?;
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let (client, io) = McpClient::start(Box::new(transport), async move {
            tokio::select! {
                _ = stopped => {}
                _ = cancelled => {}
            }
        });
        let lease = ProjectConnection { stop, io };
        let client = Arc::new(client);
        match tokio::time::timeout(timeout, Self::discover(&client)).await {
            Ok(Ok(defs)) => {
                let tools = build_tools(name, defs, &client, None)
                    .into_iter()
                    .map(|tool| tool as SharedTool)
                    .collect();
                Ok((tools, lease))
            }
            _ => {
                lease.close().await?;
                anyhow::bail!("project MCP discovery failed or timed out");
            }
        }
    }

    fn empty(id: String, search_connection_error: BraveSearchError) -> Self {
        Self {
            id,
            tools: Arc::new(RwLock::new(Arc::new(Vec::new()))),
            health: ProviderHealth::Unavailable,
            search_connection_error,
        }
    }

    /// The fallible core of the stdio connect: spawn the child, then run the
    /// shared [`handshake`](Self::handshake). Tool *wrapping* happens in
    /// [`build_tools`] so the same path serves connect and a later
    /// `tools/list_changed` refresh.
    async fn connect_inner(
        server_name: &str,
        command: &str,
        args: &[String],
        env: &[(String, String)],
        connect_timeout: Duration,
    ) -> anyhow::Result<(Arc<McpClient>, Vec<McpToolDef>)> {
        let transport = StdioTransport::spawn(command, args, env).context(McpUnavailable(
            "MCP stdio server could not be started".into(),
        ))?;
        Self::handshake(server_name, Box::new(transport), connect_timeout).await
    }

    /// Transport-agnostic handshake + discovery: wrap any [`Transport`] in a
    /// client, run `initialize` → `tools/list` under one overall deadline, and
    /// return the shared client and discovered tool defs. Shared by the stdio and
    /// streamable-HTTP paths (OCEAN-166) so both negotiate identically.
    ///
    /// Bounded by `connect_timeout` end-to-end so a hung server can't wedge
    /// startup. A later tool call brings its own limit.
    ///
    /// The client multiplexes internally (OCEAN-44): its methods take `&self` and
    /// a single I/O task owns the transport, so concurrent callers don't
    /// serialize. We therefore share it as a plain `Arc`, with no outer mutex.
    async fn handshake(
        server_name: &str,
        transport: Box<dyn crate::transport::Transport + Send>,
        connect_timeout: Duration,
    ) -> anyhow::Result<(Arc<McpClient>, Vec<McpToolDef>)> {
        let client = Arc::new(McpClient::new(transport));

        let defs = tokio::time::timeout(connect_timeout, Self::discover(&client))
            .await
            .with_context(|| format!("MCP server `{server_name}` connect timed out"))??;
        Ok((client, defs))
    }

    async fn discover(client: &McpClient) -> anyhow::Result<Vec<McpToolDef>> {
        client.initialize("ocean").await?;
        client.list_tools().await
    }
}

/// Wrap discovered tool definitions into namespaced [`SharedTool`]s bound to the
/// shared client. Shared by initial connect and `tools/list_changed` refresh so
/// both produce identically-shaped tools.
fn build_tools(
    server_name: &str,
    defs: Vec<McpToolDef>,
    client: &Arc<McpClient>,
    limit: Option<Duration>,
) -> Vec<Arc<McpTool>> {
    defs.into_iter()
        .map(|def| {
            Arc::new(McpTool {
                namespaced_name: format!("mcp{NS}{server_name}{NS}{}", def.name),
                remote_name: def.name,
                description: def.description.unwrap_or_else(|| "MCP tool".to_string()),
                parameters: normalize_schema(def.input_schema),
                client: client.clone(),
                limit,
            })
        })
        .collect()
}

/// How many times to attempt a `tools/list` re-fetch after a
/// `tools/list_changed` notification before giving up and keeping the previous
/// snapshot. A server that just changed its tools but briefly errors on re-list
/// would otherwise leave the agent calling a stale tool table until the next
/// notification — which may never come (OCEAN-175).
const REFETCH_MAX_ATTEMPTS: u32 = 4;

/// Base delay for the bounded exponential backoff between re-fetch attempts.
/// Delays grow `BASE`, `BASE*2`, `BASE*4`, … capped at [`REFETCH_MAX_BACKOFF`].
const REFETCH_BASE_BACKOFF: Duration = Duration::from_millis(200);

/// Ceiling for the per-attempt backoff delay so a flapping server can't push the
/// retry spacing arbitrarily high.
const REFETCH_MAX_BACKOFF: Duration = Duration::from_secs(5);

/// Re-fetch the tool list with bounded retry + exponential backoff (OCEAN-175).
///
/// Calls `fetch` up to [`REFETCH_MAX_ATTEMPTS`] times, sleeping a capped,
/// exponentially-growing delay between attempts. Returns the first successful
/// list, or the last error after exhausting attempts — it never spins forever.
/// Generic over the fetcher and the sleeper so the retry/backoff policy is
/// unit-testable without a live MCP server (tests inject a no-op sleep and a
/// counting fetcher); the real watcher passes `client.list_tools()` and
/// `tokio::time::sleep`.
async fn refetch_tools_with_retry<Fetch, Fut, Sleep, SleepFut>(
    server_name: &str,
    mut fetch: Fetch,
    mut sleep: Sleep,
) -> anyhow::Result<Vec<McpToolDef>>
where
    Fetch: FnMut() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Vec<McpToolDef>>>,
    Sleep: FnMut(Duration) -> SleepFut,
    SleepFut: std::future::Future<Output = ()>,
{
    let mut last_err: Option<anyhow::Error> = None;
    for attempt in 1..=REFETCH_MAX_ATTEMPTS {
        match fetch().await {
            Ok(defs) => return Ok(defs),
            Err(e) => {
                last_err = Some(e);
                // Don't sleep after the final attempt — give up immediately.
                if attempt < REFETCH_MAX_ATTEMPTS {
                    // Exponential backoff, capped: BASE * 2^(attempt-1).
                    let backoff = REFETCH_BASE_BACKOFF
                        .saturating_mul(1u32 << (attempt - 1))
                        .min(REFETCH_MAX_BACKOFF);
                    tracing::warn!(
                        server = %server_name,
                        attempt,
                        max_attempts = REFETCH_MAX_ATTEMPTS,
                        backoff_ms = backoff.as_millis() as u64,
                        error = %last_err.as_ref().unwrap(),
                        "MCP tools/list re-fetch failed; retrying after backoff"
                    );
                    sleep(backoff).await;
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("MCP tools/list re-fetch failed")))
}

/// Spawn a background task that, each time the server announces
/// `tools/list_changed`, re-fetches `tools/list` and atomically swaps the cached
/// snapshot (OCEAN-32). The re-fetch is retried with bounded exponential backoff
/// (OCEAN-175) so a transient error right after a change doesn't strand the agent
/// on a stale tool table; only after every attempt fails do we give up and keep
/// the previous snapshot. The task ends when the client is dropped (the `Notify`
/// handle's last sender goes away) — i.e. when the provider is torn down.
fn spawn_tools_changed_watcher(
    server_name: String,
    client: Arc<McpClient>,
    cache: ToolCache,
    signal: Arc<tokio::sync::Notify>,
    limit: Option<Duration>,
) {
    tokio::spawn(async move {
        loop {
            signal.notified().await;
            tracing::info!(server = %server_name, "refreshing MCP tool list after list_changed");
            let fetched =
                refetch_tools_with_retry(&server_name, || client.list_tools(), tokio::time::sleep)
                    .await;
            match fetched {
                Ok(defs) => {
                    let count = defs.len();
                    let rebuilt = build_tools(&server_name, defs, &client, limit);
                    // Atomic swap: replace the whole Arc under a write lock so a
                    // concurrent reader sees either the old or new list, never a
                    // partial one.
                    *cache.write().await = Arc::new(rebuilt);
                    tracing::info!(
                        server = %server_name,
                        tools = count,
                        "MCP tool list refreshed after list_changed"
                    );
                }
                Err(e) => {
                    tracing::warn!(
                        server = %server_name,
                        attempts = REFETCH_MAX_ATTEMPTS,
                        error = %e,
                        "MCP tools/list re-fetch failed after all retries; keeping previous tool list"
                    );
                }
            }
        }
    });
}

#[async_trait]
impl CapabilityProvider for McpProvider {
    fn id(&self) -> &str {
        &self.id
    }

    async fn tools(&self, _ctx: &SessionContext) -> Vec<SharedTool> {
        // Clone the current snapshot's contents under a short read lock. Cloning
        // the `SharedTool` Arcs is cheap; the lock is released immediately.
        let snapshot = self.tools.read().await.clone();
        snapshot
            .iter()
            .cloned()
            .map(|tool| tool as SharedTool)
            .collect()
    }

    async fn health(&self) -> ProviderHealth {
        self.health
    }
}

/// A single MCP tool, presented to the agent as an [`AgentTool`]. `execute`
/// forwards to the live server via the shared client.
struct McpTool {
    namespaced_name: String,
    remote_name: String,
    description: String,
    parameters: Value,
    client: Arc<McpClient>,
    /// The server's `timeout_secs`, if it has one.
    limit: Option<Duration>,
}

/// How much later than the call itself the agent loop gives up, so that the
/// call can say what happened.
const TIMEOUT_GRACE: Duration = Duration::from_secs(5);

impl McpTool {
    fn limit(&self) -> Duration {
        self.limit.unwrap_or_else(default_tool_timeout)
    }
}

#[async_trait]
impl AgentTool for McpTool {
    fn name(&self) -> &str {
        &self.namespaced_name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters(&self) -> Value {
        self.parameters.clone()
    }

    /// MCP tools mutate external systems; require permission by default, same as
    /// `bash`/`write`/`edit`.
    fn requires_permission(&self) -> bool {
        true
    }

    fn execute_timeout(&self, _args: &Value) -> Duration {
        self.limit().saturating_add(TIMEOUT_GRACE)
    }

    async fn execute(&self, _tool_call_id: &str, args: Value) -> Result<AgentToolResult, String> {
        // No lock across the call: the client multiplexes internally, so a slow
        // call here does not block other sessions' calls to the same server
        // (OCEAN-44).
        match self
            .client
            .call_tool(&self.remote_name, args, self.limit())
            .await
        {
            Ok(res) if res.is_error => {
                // Tool-execution error: surface as an error tool result so the
                // model can react, not as a hard failure.
                let mut text = res.text();
                if text.is_empty() {
                    text = format!("MCP tool `{}` reported an error", self.remote_name);
                }
                let images = res.content.iter().filter(|c| c.as_text().is_none());
                let others = images.count() + res.files.len();
                if others > 0 {
                    text.push_str(&format!(
                        "\n[{others} image(s) or file(s) of this failed result were not kept]"
                    ));
                }
                Err(text)
            }
            Ok(res) => Ok(AgentToolResult {
                // Preserve the full content blocks (text + image), so image
                // results reach the model instead of being flattened to a
                // placeholder string.
                content: res.content,
                files: res.files,
                ..Default::default()
            }),
            Err(e) => Err(bounded_error(format!("MCP call failed: {e:#}"))),
        }
    }
}

/// Ensure the advertised schema is a JSON object (providers require an object
/// schema). A server that omits `inputSchema` gets a permissive empty object.
fn normalize_schema(schema: Value) -> Value {
    if schema.is_object() {
        schema
    } else {
        serde_json::json!({ "type": "object" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn unique_test_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "ocean-mcp-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock should follow the Unix epoch")
                .as_nanos()
        ))
    }

    fn def(name: &str) -> McpToolDef {
        McpToolDef {
            name: name.to_string(),
            description: None,
            input_schema: serde_json::json!({ "type": "object" }),
        }
    }

    /// A `sleep` that records each requested delay but never actually waits, so
    /// the retry/backoff policy can be tested without spending real time.
    fn noop_sleep(slept: &Cell<u32>) -> impl FnMut(Duration) -> std::future::Ready<()> + '_ {
        move |_d| {
            slept.set(slept.get() + 1);
            std::future::ready(())
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn connect_project_fails_before_spawning_when_cancelled() {
        let marker = unique_test_path("cancelled-marker");
        let args = vec!["-c".to_string(), format!("touch '{}'", marker.display())];

        let result = McpProvider::connect_project(
            "cancelled",
            "/bin/sh",
            &args,
            &[],
            &std::env::temp_dir(),
            Duration::from_secs(2),
            std::future::ready(()),
        )
        .await;

        assert!(result.is_err(), "pre-cancelled connection should fail");
        assert!(!marker.exists(), "server command must not be spawned");
    }

    #[tokio::test]
    async fn connect_project_returns_error_for_missing_command() {
        let command = unique_test_path("missing-command");

        let result = tokio::time::timeout(
            Duration::from_secs(2),
            McpProvider::connect_project(
                "missing",
                command.to_str().expect("temporary path should be UTF-8"),
                &[],
                &[],
                &std::env::temp_dir(),
                Duration::from_secs(2),
                std::future::pending(),
            ),
        )
        .await
        .expect("missing command should fail within two seconds");

        assert!(result.is_err(), "missing command should return an error");
    }

    // OCEAN-175: a re-fetch that fails N-1 times then succeeds must NOT leave the
    // cache stale — the helper retries and returns the eventual success.
    #[tokio::test]
    async fn retry_succeeds_after_transient_failures() {
        let calls = Cell::new(0u32);
        let slept = Cell::new(0u32);
        // Fail on the first (MAX-1) attempts, then succeed on the last one.
        let fetch = || {
            let n = calls.get() + 1;
            calls.set(n);
            async move {
                if n < REFETCH_MAX_ATTEMPTS {
                    Err(anyhow::anyhow!("transient list error #{n}"))
                } else {
                    Ok(vec![def("alpha"), def("beta")])
                }
            }
        };

        let result = refetch_tools_with_retry("srv", fetch, noop_sleep(&slept)).await;

        let defs = result.expect("should eventually succeed");
        assert_eq!(defs.len(), 2);
        assert_eq!(defs[0].name, "alpha");
        // Exactly MAX attempts were made, with a backoff sleep before each retry.
        assert_eq!(calls.get(), REFETCH_MAX_ATTEMPTS);
        assert_eq!(slept.get(), REFETCH_MAX_ATTEMPTS - 1);
    }

    // OCEAN-175: if every attempt fails, the helper gives up (no infinite spin),
    // returns the last error, and does not sleep after the final attempt. The
    // caller (watcher) then keeps the previous snapshot.
    #[tokio::test]
    async fn retry_gives_up_after_all_attempts_fail() {
        let calls = Cell::new(0u32);
        let slept = Cell::new(0u32);
        let fetch = || {
            let n = calls.get() + 1;
            calls.set(n);
            async move { Err::<Vec<McpToolDef>, _>(anyhow::anyhow!("persistent error #{n}")) }
        };

        let result = refetch_tools_with_retry("srv", fetch, noop_sleep(&slept)).await;

        let err = result.expect_err("should give up and return the last error");
        // Last error is surfaced, not a generic one.
        assert!(err
            .to_string()
            .contains(&format!("#{REFETCH_MAX_ATTEMPTS}")));
        // Bounded: exactly MAX attempts, capped — never spins forever.
        assert_eq!(calls.get(), REFETCH_MAX_ATTEMPTS);
        // No sleep after the final attempt.
        assert_eq!(slept.get(), REFETCH_MAX_ATTEMPTS - 1);
    }

    // A first-attempt success short-circuits: no retries, no sleeps.
    #[tokio::test]
    async fn retry_first_attempt_success_no_backoff() {
        let calls = Cell::new(0u32);
        let slept = Cell::new(0u32);
        let fetch = || {
            calls.set(calls.get() + 1);
            async move { Ok(vec![def("only")]) }
        };

        let defs = refetch_tools_with_retry("srv", fetch, noop_sleep(&slept))
            .await
            .expect("first attempt should succeed");

        assert_eq!(defs.len(), 1);
        assert_eq!(calls.get(), 1);
        assert_eq!(slept.get(), 0);
    }

    // Backoff grows exponentially and is capped at REFETCH_MAX_BACKOFF, so a
    // flapping server can't push the retry spacing arbitrarily high.
    #[tokio::test]
    async fn backoff_is_exponential_and_capped() {
        let recorded: std::cell::RefCell<Vec<Duration>> = std::cell::RefCell::new(Vec::new());
        let fetch = || async { Err::<Vec<McpToolDef>, _>(anyhow::anyhow!("always fails")) };
        let sleep = |d: Duration| {
            recorded.borrow_mut().push(d);
            std::future::ready(())
        };

        let _ = refetch_tools_with_retry("srv", fetch, sleep).await;

        let delays = recorded.borrow();
        assert_eq!(delays.len() as u32, REFETCH_MAX_ATTEMPTS - 1);
        // Each successive delay is >= the previous (monotonic), and none exceeds
        // the cap.
        for w in delays.windows(2) {
            assert!(w[1] >= w[0], "backoff should not decrease: {w:?}");
        }
        for d in delays.iter() {
            assert!(*d <= REFETCH_MAX_BACKOFF, "backoff exceeded cap: {d:?}");
        }
        // First retry uses the base delay.
        assert_eq!(delays[0], REFETCH_BASE_BACKOFF);
    }

    // An object schema is the one valid shape: it must pass through unchanged
    // (properties, required, and any other keys included), byte-for-byte.
    #[test]
    fn normalize_schema_returns_object_schema_unchanged() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "file to read" },
                "offset": { "type": "integer", "default": 0 }
            },
            "required": ["path"],
            "additionalProperties": false
        });

        let normalized = normalize_schema(schema.clone());
        assert_eq!(normalized, schema);
        // Byte-for-byte: the serialized document is identical too.
        assert_eq!(
            serde_json::to_string(&normalized).unwrap(),
            serde_json::to_string(&schema).unwrap()
        );
    }

    // An empty object is still an object schema (no properties): it stays `{}`
    // rather than being rewritten to `{"type":"object"}`.
    #[test]
    fn normalize_schema_keeps_empty_object_as_is() {
        let schema = serde_json::json!({});
        assert_eq!(normalize_schema(schema), serde_json::json!({}));
    }

    // Every non-object shape — null (server omitted inputSchema), array,
    // string, number, bool — degrades to the permissive `{"type":"object"}`.
    #[test]
    fn normalize_schema_defaults_non_objects_to_object() {
        let expected = serde_json::json!({ "type": "object" });
        assert_eq!(normalize_schema(Value::Null), expected);
        assert_eq!(normalize_schema(serde_json::json!(["a", "b"])), expected);
        assert_eq!(normalize_schema(serde_json::json!("object")), expected);
        assert_eq!(normalize_schema(serde_json::json!(42)), expected);
        assert_eq!(normalize_schema(serde_json::json!(1.5)), expected);
        assert_eq!(normalize_schema(serde_json::json!(true)), expected);
        assert_eq!(normalize_schema(serde_json::json!(false)), expected);
    }
}
