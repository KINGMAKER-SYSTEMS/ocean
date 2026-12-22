//! The MCP client: drives one server connection through the lifecycle
//! (`initialize` → `notifications/initialized`), discovers tools
//! (`tools/list`, following pagination), and invokes them (`tools/call`).
//!
//! ## Concurrency (OCEAN-44)
//!
//! A single MCP server connection is one duplex line-stream shared across every
//! session that can reach the server's tools. The naive design — wrap the whole
//! client in one `Mutex` and hold it for the entire request round-trip — turns
//! that shared stream into a head-of-line bottleneck: a slow `tools/call` in
//! session A holds the lock and blocks session B's unrelated call for the full
//! duration (up to the 30s per-request timeout).
//!
//! This client removes that blocking by **multiplexing** over the stream. A
//! dedicated background **I/O task** owns the transport and is the only thing
//! that ever touches it — so reads and writes never interleave across callers.
//! Callers don't lock the client across the await:
//!
//! 1. allocate a request id (atomic counter, no lock),
//! 2. register a `oneshot` waiter under a *brief* registry lock,
//! 3. hand the framed line to the I/O task over an mpsc channel (the task does
//!    the actual `send`, so writes are serialized without callers blocking each
//!    other),
//! 4. await the `oneshot` — lock-free — bounded by the per-request timeout.
//!
//! The I/O task reads each inbound line and routes responses to the matching
//! waiter by id; `tools/list_changed` notifications fire the `tools_changed`
//! signal; everything else is logged and dropped. Because awaiting the response
//! holds no lock, two concurrent `call_tool`s on the same server now overlap
//! instead of serializing — a slow A no longer blocks B.
//!
//! All public methods therefore take `&self`: the provider no longer needs an
//! outer `Mutex<McpClient>`, just an `Arc<McpClient>`.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Context, Result};
use ocean_protocol::Content;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::time::{timeout, timeout_at, Duration, Instant};

use crate::jsonrpc::{Incoming, Notification, Request};
use crate::transport::Transport;

/// The MCP method a server sends to announce its tool list changed. Receiving
/// this invalidates the provider's cached tool snapshot (OCEAN-32).
const TOOLS_LIST_CHANGED: &str = "notifications/tools/list_changed";

/// Protocol version this client speaks. The server echoes the same version if
/// it supports it, or negotiates down; we accept whatever it returns.
pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// A tool as advertised by an MCP server's `tools/list`.
#[derive(Debug, Clone, Deserialize)]
pub struct McpToolDef {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    /// JSON Schema for the tool's arguments. MCP calls this `inputSchema`.
    #[serde(default, rename = "inputSchema")]
    pub input_schema: Value,
}

/// Result of a `tools/call`: the server's content blocks mapped onto Ocean's
/// shared [`Content`] model, plus the error flag.
#[derive(Debug, Clone)]
pub struct McpCallResult {
    /// The result's content blocks. `text` blocks become [`Content::Text`];
    /// `image` blocks are preserved as [`Content::Image`] (base64 + mime) so the
    /// model actually receives the image rather than a dropped placeholder.
    /// Genuinely unsupported kinds (audio, embedded resources) are logged and
    /// rendered as a text placeholder so the model knows content was elided.
    pub content: Vec<Content>,
    /// The server's `isError` flag (tool-execution error, distinct from a
    /// protocol error which surfaces as `Err`).
    pub is_error: bool,
}

impl McpCallResult {
    /// Concatenated text of all text blocks. Used for the error path (the model
    /// surfaces a tool error as a string) and for callers that only want text.
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|c| c.as_text())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// The outcome the I/O task routes back to a waiting request: either the
/// JSON-RPC `result` (or `Null`) or a typed error from the response's
/// `error` object or a terminal transport failure.
type ResponseSlot = oneshot::Sender<Result<Value>>;

/// Pending-response registry: request id → its waiter. Locked only briefly to
/// insert/remove — never across the await of the response itself.
type Pending = Arc<Mutex<HashMap<u64, ResponseSlot>>>;

/// A transport shutdown or request deadline, distinct from a peer rejection.
#[derive(Debug)]
pub(crate) struct McpUnavailable(pub(crate) String);

impl std::fmt::Display for McpUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for McpUnavailable {}

struct PendingRequest<'a> {
    pending: &'a Pending,
    id: u64,
}

impl Drop for PendingRequest<'_> {
    fn drop(&mut self) {
        self.pending.lock().unwrap().remove(&self.id);
    }
}

/// One line queued for the I/O task to write. An optional `ack` lets `notify()`
/// surface a transport write error (a request, by contrast, waits on its
/// response slot, so it leaves `ack` empty).
struct Outgoing {
    line: String,
    deadline: Instant,
    request_id: Option<u64>,
    ack: Option<oneshot::Sender<Result<()>>>,
}

pub struct McpClient {
    /// Channel into the I/O task: every outbound line goes through here so the
    /// task — the sole owner of the transport — performs the actual write. This
    /// serializes writes without forcing callers to hold a lock across their
    /// response wait.
    outbound: mpsc::UnboundedSender<Outgoing>,
    /// Monotonic request id source. Atomic so `request()` needs no lock to
    /// allocate an id.
    next_id: AtomicU64,
    /// Pending responses keyed by request id. The I/O task removes and fires the
    /// matching `oneshot` when a response arrives.
    pending: Pending,
    /// Per-request timeout. Bounds the whole request, so a slow or silent server
    /// can't make a caller wait forever. The spec requires senders to time out
    /// rather than hang.
    request_timeout: Duration,
    /// Notified whenever a `tools/list_changed` notification is observed by the
    /// I/O task. The provider waits on this to trigger a background re-fetch +
    /// atomic swap of its cached tool list (OCEAN-32).
    tools_changed: Arc<Notify>,
}

impl McpClient {
    pub fn new(transport: Box<dyn Transport + Send>) -> Self {
        Self::start(transport, std::future::pending()).0
    }

    pub(crate) fn start(
        transport: Box<dyn Transport + Send>,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> (Self, tokio::task::JoinHandle<Result<()>>) {
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let tools_changed = Arc::new(Notify::new());
        let (outbound_tx, outbound_rx) = mpsc::unbounded_channel::<Outgoing>();

        // The I/O task owns the transport outright and is the *only* thing that
        // touches it — so reads and writes never interleave across callers.
        let io = spawn_io_task(
            transport,
            outbound_rx,
            pending.clone(),
            tools_changed.clone(),
            stop,
        );

        (
            Self {
                outbound: outbound_tx,
                next_id: AtomicU64::new(1),
                pending,
                request_timeout: Duration::from_secs(30),
                tools_changed,
            },
            io,
        )
    }

    /// A handle that fires each time the server announces `tools/list_changed`.
    /// The provider clones this and spawns a watcher that re-discovers tools.
    pub fn tools_changed_signal(&self) -> Arc<Notify> {
        self.tools_changed.clone()
    }

    /// Override the per-request timeout. (Connect bounds the handshake with its
    /// own outer deadline, so it deliberately does NOT call this — live calls
    /// keep the default. Retained as public API for embedders that want a custom
    /// timeout.)
    #[allow(dead_code)]
    pub fn with_timeout(mut self, d: Duration) -> Self {
        self.request_timeout = d;
        self
    }

    fn take_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Run the initialize handshake. Returns the server's reported name, when
    /// present. Sends `initialize`, waits for the result, then fires the
    /// `notifications/initialized` notification as required before any other
    /// requests.
    pub async fn initialize(&self, client_name: &str) -> Result<String> {
        let params = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": client_name, "version": env!("CARGO_PKG_VERSION") }
        });
        let result = self
            .request("initialize", Some(params))
            .await
            .context("MCP initialize")?;

        // Best-effort: pull the server name for logs. Non-fatal if absent.
        let server_name = result
            .get("serverInfo")
            .and_then(|s| s.get("name"))
            .and_then(|n| n.as_str())
            .unwrap_or("unknown")
            .to_string();

        // Required: tell the server we're ready before issuing more requests.
        self.notify("notifications/initialized", None)
            .await
            .context("MCP initialized notification")?;

        Ok(server_name)
    }

    /// List all tools, following `nextCursor` pagination to completion.
    pub async fn list_tools(&self) -> Result<Vec<McpToolDef>> {
        #[derive(Deserialize)]
        struct ListResult {
            #[serde(default)]
            tools: Vec<McpToolDef>,
            #[serde(default, rename = "nextCursor")]
            next_cursor: Option<String>,
        }

        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let params = cursor.as_ref().map(|c| json!({ "cursor": c }));
            let result = self.request("tools/list", params).await?;
            let page: ListResult =
                serde_json::from_value(result).context("parse tools/list result")?;
            all.extend(page.tools);
            match page.next_cursor {
                Some(c) if !c.is_empty() => cursor = Some(c),
                _ => break,
            }
        }
        Ok(all)
    }

    /// Invoke a tool by its server-side name with JSON arguments.
    pub async fn call_tool(&self, name: &str, arguments: Value) -> Result<McpCallResult> {
        let result = self
            .call_raw_tool(name, arguments, Instant::now() + self.request_timeout)
            .await?;

        let is_error = result
            .get("isError")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let content = result
            .get("content")
            .and_then(|c| c.as_array())
            .map(|blocks| map_content(name, blocks))
            .unwrap_or_default();

        Ok(McpCallResult { content, is_error })
    }

    /// Invoke a tool with a caller-supplied deadline and retain its MCP envelope
    /// for adapters that need to distinguish absent and empty content.
    pub(crate) async fn call_raw_tool(
        &self,
        name: &str,
        arguments: Value,
        deadline: Instant,
    ) -> Result<Value> {
        let params = json!({ "name": name, "arguments": arguments });
        self.request_until("tools/call", Some(params), deadline)
            .await
    }

    /// Best-effort shutdown signal. The real teardown happens when the last
    /// `McpClient` is dropped: that closes the `outbound` channel, the I/O task
    /// observes the close and shuts the transport down. Retained as an awaitable
    /// API for callers that previously relied on `close()`.
    pub async fn close(&self) -> Result<()> {
        Ok(())
    }

    /// Send a request and await its response, multiplexed over the shared stream.
    ///
    /// Registers a response slot, hands the framed line to the I/O task, then
    /// awaits the slot bounded by `request_timeout`. Crucially, **no lock is held
    /// across the await** — concurrent requests from other sessions proceed in
    /// parallel rather than queuing behind this one (OCEAN-44).
    async fn request(&self, method: &str, params: Option<Value>) -> Result<Value> {
        self.request_until(method, params, Instant::now() + self.request_timeout)
            .await
    }

    async fn request_until(
        &self,
        method: &str,
        params: Option<Value>,
        deadline: Instant,
    ) -> Result<Value> {
        let id = self.take_id();
        let req = Request::new(id, method, params);
        let line = serde_json::to_string(&req)?;
        let timed_out = || McpUnavailable(format!("MCP request `{method}` timed out"));
        if deadline <= Instant::now() {
            return Err(timed_out().into());
        }

        // Register the waiter BEFORE sending so a fast server can't answer before
        // we're listening for it.
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let _slot = PendingRequest {
            pending: &self.pending,
            id,
        };

        // Hand the line to the I/O task to write. If the channel is closed the
        // I/O task is gone (server exited / transport dropped).
        if self
            .outbound
            .send(Outgoing {
                line,
                deadline,
                request_id: Some(id),
                ack: None,
            })
            .is_err()
        {
            return Err(McpUnavailable(format!(
                "MCP request `{method}` failed: connection closed"
            ))
            .into());
        }

        // The guard also removes the slot when the caller drops the future.
        match timeout_at(deadline, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(McpUnavailable(format!(
                "MCP server closed the connection during `{method}`"
            ))
            .into()),
            Err(_) => Err(timed_out().into()),
        }
    }

    /// Fire a notification (no id, no response expected). Still routed through
    /// the I/O task so it can't interleave with a concurrent request's write;
    /// awaits completion (HTTP acknowledges the bounded notification POST).
    async fn notify(&self, method: &str, params: Option<Value>) -> Result<()> {
        let note = Notification::new(method, params);
        let line = serde_json::to_string(&note)?;
        let (ack_tx, ack_rx) = oneshot::channel::<Result<()>>();
        self.outbound
            .send(Outgoing {
                line,
                deadline: Instant::now() + self.request_timeout,
                request_id: None,
                ack: Some(ack_tx),
            })
            .map_err(|_| anyhow!("MCP notify `{method}` failed: connection closed"))?;
        ack_rx
            .await
            .map_err(|_| anyhow!("MCP notify `{method}` failed: connection closed"))?
    }
}

/// Spawn the single I/O task that owns the transport. It drives both directions:
/// drains the outbound channel to write framed lines, and reads inbound lines to
/// route responses to waiters / fire the `tools_changed` signal. Owning the
/// transport in one task is what makes concurrent callers safe without a lock
/// held across the round-trip (OCEAN-44).
fn spawn_io_task(
    mut transport: Box<dyn Transport + Send>,
    mut outbound: mpsc::UnboundedReceiver<Outgoing>,
    pending: Pending,
    tools_changed: Arc<Notify>,
    stop: impl Future<Output = ()> + Send + 'static,
) -> tokio::task::JoinHandle<Result<()>> {
    tokio::spawn(async move {
        let reason = tokio::select! {
            biased;
            _ = stop => "MCP connection scope ended".to_owned(),
            reason = McpClient::drive_transport(&mut *transport, &mut outbound, &pending, &tools_changed) => reason,
        };
        // Stop admission and release waiters before bounded transport cleanup.
        outbound.close();
        drop(outbound);
        fail_all_pending(&pending, &reason);
        timeout(Duration::from_secs(1), transport.close())
            .await
            .context("MCP transport cleanup timed out")?
    })
}

impl McpClient {
    async fn drive_transport(
        transport: &mut dyn Transport,
        outbound: &mut mpsc::UnboundedReceiver<Outgoing>,
        pending: &Pending,
        tools_changed: &Notify,
    ) -> String {
        loop {
            tokio::select! {
                // Outbound: a caller queued a line to write.
                maybe_out = outbound.recv() => {
                    let Some(out) = maybe_out else {
                        break "MCP client closed the connection".to_string();
                    };
                    if out.request_id.is_some_and(|id| !pending.lock().unwrap().contains_key(&id)) {
                        continue;
                    }
                    let remaining = out.deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        if let Some(ack) = out.ack {
                            let _ = ack.send(Err(anyhow!("MCP notification timed out before send")));
                        }
                        continue;
                    }
                    let result = match out.ack {
                        Some(ack) => transport.send_with_ack(&out.line, remaining, ack).await,
                        None => transport.send_with_timeout(&out.line, remaining).await,
                    };
                    if let Err(error) = result {
                        // A synchronous send failure is terminal. Background HTTP
                        // POST failures are delivered through the ack or response.
                        let reason = transport_error_message("send", &error);
                        tracing::warn!(error = %reason, "closing MCP connection");
                        break reason;
                    }
                }

                read = transport.recv() => {
                    match read {
                        Ok(Some(raw)) => {
                            route_inbound(&raw, pending, tools_changed);
                        }
                        Ok(None) => break "MCP server closed the connection".to_string(),
                        Err(error) => {
                            let reason = transport_error_message("read", &error);
                            tracing::warn!(error = %reason, "closing MCP connection");
                            break reason;
                        }
                    }
                }
            }
        }
    }
}

/// A terminal transport error may contain a large diagnostic. Bound the
/// diagnostic before copying it to every pending caller, retaining the outer
/// operation and the start of the original error chain.
fn transport_error_message(operation: &str, error: &anyhow::Error) -> String {
    const MAX_ERROR_BYTES: usize = 4096;
    const TRUNCATED: &str = " [error detail truncated]";
    let mut message = format!("MCP transport {operation} failed: {error:#}");
    if message.len() > MAX_ERROR_BYTES {
        let mut end = MAX_ERROR_BYTES - TRUNCATED.len();
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        message.truncate(end);
        message.push_str(TRUNCATED);
    }
    message
}

/// Parse one inbound line and route it: a response goes to its waiter by id; a
/// `tools/list_changed` notification fires the signal; anything else is logged.
fn route_inbound(raw: &str, pending: &Pending, tools_changed: &Notify) {
    let msg: Incoming = match serde_json::from_str(raw) {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(error = %e, "unparseable MCP message; skipping");
            return;
        }
    };

    if !msg.is_response() {
        // Server-initiated notification. `tools/list_changed` invalidates the
        // provider's cached tool snapshot (OCEAN-32).
        //
        // Scope: notifications are logged and dropped — there is no dispatch
        // table beyond the single `tools/list_changed` case. Any future MCP
        // server emitting other notifications (progress, resource updates,
        // log messages, etc.) will be silently dropped here. Upgrade path: a
        // `broadcast::channel` for async notifications that subscribers can
        // observe, replacing this single-signal `Notify`. The `trace!` below
        // keeps the drop visible when debugging until then.
        if let Some(m) = &msg.method {
            if m == TOOLS_LIST_CHANGED {
                tracing::info!(
                    notification = %m,
                    "MCP tools/list_changed received; invalidating cached tool list"
                );
                tools_changed.notify_one();
            } else {
                tracing::trace!(
                    notification = %m,
                    "dropping unhandled MCP server notification (no dispatch table)"
                );
            }
        }
        return;
    }

    // A response: pull the matching waiter by id and deliver. MCP ids are the
    // numbers we sent (string-encoded ids accepted via `response_id`).
    let Some(id) = response_id(&msg) else {
        tracing::warn!(got = ?msg.id, "MCP response with unusable id; skipping");
        return;
    };
    let slot = pending.lock().unwrap().remove(&id);
    match slot {
        Some(tx) => {
            let payload = if let Some(err) = msg.error {
                Err(err.into())
            } else {
                Ok(msg.result.unwrap_or(Value::Null))
            };
            // If the receiver is gone (caller timed out), this just drops.
            let _ = tx.send(payload);
        }
        None => {
            tracing::warn!(id, "out-of-order or stale MCP response; no waiter");
        }
    }
}

/// Extract the numeric id from a response, accepting a string-encoded number
/// (some servers echo ids as strings).
fn response_id(msg: &Incoming) -> Option<u64> {
    match &msg.id {
        Some(Value::Number(n)) => n.as_u64(),
        Some(Value::String(s)) => s.parse::<u64>().ok(),
        _ => None,
    }
}

/// Complete each still-pending request exactly once with the terminal reason.
/// A cancelled caller simply drops its result; its registry entry is still removed.
fn fail_all_pending(pending: &Pending, reason: &str) {
    let slots = std::mem::take(&mut *pending.lock().unwrap());
    for (_, slot) in slots {
        let _ = slot.send(Err(McpUnavailable(reason.to_string()).into()));
    }
}

/// Total bytes of TEXT content retained per MCP tool call. Servers are
/// third-party processes — a rogue or verbose one can return a response of any
/// size, and pre-cap that arrived as one unbounded `String` in daemon RAM (the
/// transcript cap only bounds what the MODEL re-reads, not what the daemon
/// holds or ships over SSE). Text past the cap is dropped with a loud marker;
/// 2 MiB matches the bash/web_fetch output caps.
const MAX_TEXT_BYTES_PER_CALL: usize = 2 * 1024 * 1024;

/// Map MCP content blocks onto Ocean's [`Content`] model.
///
/// - `text` → [`Content::Text`].
/// - `image` → [`Content::Image`] (base64 data + mime). Previously these were
///   silently dropped behind an `[image content omitted]` placeholder; now the
///   image actually reaches the model. MCP image blocks are
///   `{ "type": "image", "data": "<base64>", "mimeType": "image/png" }`.
/// - anything else (audio, embedded resources, unknown kinds) is genuinely
///   unsupported by the content model today: it is logged clearly and replaced
///   with a text placeholder so the model knows content was elided rather than
///   the call having returned nothing.
fn map_content(tool_name: &str, blocks: &[Value]) -> Vec<Content> {
    let mut out = Vec::new();
    let mut text_budget = MAX_TEXT_BYTES_PER_CALL;
    let mut capped = false;
    for b in blocks {
        match b.get("type").and_then(|t| t.as_str()) {
            Some("text") => {
                if let Some(t) = b.get("text").and_then(|t| t.as_str()) {
                    if capped {
                        continue; // budget already spent; the marker was pushed
                    }
                    if t.len() > text_budget {
                        // Cut on a char boundary at the remaining budget.
                        let mut cut = text_budget;
                        while cut > 0 && !t.is_char_boundary(cut) {
                            cut -= 1;
                        }
                        out.push(Content::text(&t[..cut]));
                        out.push(Content::text(format!(
                            "[MCP result capped at {MAX_TEXT_BYTES_PER_CALL} bytes of text; \
                             remainder dropped]"
                        )));
                        tracing::warn!(
                            tool = %tool_name,
                            "MCP tool text result exceeded the per-call cap; truncated"
                        );
                        capped = true;
                        continue;
                    }
                    text_budget -= t.len();
                    out.push(Content::text(t));
                }
            }
            Some("image") => match image_block(b) {
                Some(content) => out.push(content),
                None => {
                    tracing::warn!(
                        tool = %tool_name,
                        "MCP image result block missing `data`/`mimeType`; dropping it"
                    );
                    out.push(Content::text(
                        "[image content omitted: malformed image block]",
                    ));
                }
            },
            Some(other) => {
                // Audio, embedded resources, and unknown kinds have no Content
                // variant today. Log loudly (so an operator can see a real tool
                // is returning content we discard) and leave a breadcrumb for
                // the model instead of silently swallowing it.
                tracing::warn!(
                    tool = %tool_name,
                    kind = %other,
                    "MCP tool returned an unsupported content block; representing it as a placeholder"
                );
                out.push(Content::text(format!(
                    "[{other} content omitted: unsupported by Ocean's content model]"
                )));
            }
            None => {}
        }
    }
    out
}

/// Build a [`Content::Image`] from an MCP `image` block, if it has the required
/// `data` (base64) and `mimeType` fields.
fn image_block(b: &Value) -> Option<Content> {
    let data = b.get("data").and_then(|d| d.as_str())?;
    let mime = b
        .get("mimeType")
        .and_then(|m| m.as_str())
        .unwrap_or("image/png");
    Some(Content::Image {
        data: data.to_string(),
        mime_type: mime.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A finite loopback HTTP peer. It reads the complete small request before
    /// replying, and closes each connection so response truncation is observable.
    async fn http_fixture(
        responses: Vec<String>,
    ) -> (McpClient, tokio::task::JoinHandle<Vec<Value>>) {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut requests = Vec::with_capacity(responses.len());
            for response in responses {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut content_length = 0;
                loop {
                    let mut line = String::new();
                    assert!(socket.read_line(&mut line).await.unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        content_length = value.trim().parse::<usize>().unwrap();
                    }
                }
                assert!(
                    content_length <= 4096,
                    "fixture accepts only small requests"
                );
                let mut body = vec![0; content_length];
                socket.read_exact(&mut body).await.unwrap();
                requests.push(serde_json::from_slice(&body).expect("fixture request must be JSON"));
                socket
                    .get_mut()
                    .write_all(response.as_bytes())
                    .await
                    .unwrap();
                socket.get_mut().shutdown().await.unwrap();
            }
            requests
        });
        let transport = crate::transport::HttpTransport::connect(&format!("http://{addr}/mcp"))
            .await
            .unwrap();
        (
            McpClient::new(Box::new(transport)).with_timeout(Duration::from_secs(60)),
            server,
        )
    }

    fn http_response(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn call_raw_tool_preserves_result_and_sends_tool_params() {
        let cases = [
            ("no_content", json!({"query": "ocean"}), json!({"meta": 1})),
            (
                "empty_content",
                json!({"limit": 2}),
                json!({"content": [], "isError": true, "meta": 2}),
            ),
        ];
        let responses = cases
            .iter()
            .enumerate()
            .map(|(index, (_, _, result))| {
                let body = json!({"jsonrpc": "2.0", "id": index + 1, "result": result});
                http_response("200 OK", &body.to_string())
            })
            .collect();
        let (client, server) = http_fixture(responses).await;

        for (name, arguments, expected) in &cases {
            let result = client
                .call_raw_tool(
                    name,
                    arguments.clone(),
                    Instant::now() + Duration::from_secs(3),
                )
                .await
                .ok()
                .expect("raw tool call should return the fixture result");
            assert_eq!(&result, expected);
        }

        let requests = server.await.expect("HTTP fixture should finish");
        assert_eq!(requests.len(), cases.len());
        for (request, (name, arguments, _)) in requests.iter().zip(cases) {
            assert_eq!(request["method"], "tools/call");
            assert_eq!(
                request["params"],
                json!({"name": name, "arguments": arguments})
            );
        }
    }

    #[tokio::test]
    async fn call_raw_tool_rejects_a_past_deadline_promptly() {
        let (client, server) = http_fixture(vec![http_response(
            "200 OK",
            r#"{"jsonrpc":"2.0","id":1,"result":{"content":[]}}"#,
        )])
        .await;
        let past = Instant::now() - Duration::from_secs(1);
        let outcome = timeout(
            Duration::from_secs(3),
            client.call_raw_tool("expired", json!({}), past),
        )
        .await;
        server.abort();
        let _ = server.await;

        let error = outcome
            .expect("a past deadline must fail before the 60s client timeout")
            .expect_err("a past deadline must not return a result");
        assert!(error
            .downcast_ref::<McpUnavailable>()
            .is_some_and(|error| { error.0 == "MCP request `tools/call` timed out" }));
    }

    #[tokio::test]
    async fn http_post_failure_is_prompt_and_keeps_connection_usable() {
        let (client, server) = http_fixture(vec![
            http_response("200 OK", r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"healthy","inputSchema":{}}]}}"#),
            http_response("200 OK", r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32601,"message":"fixture RPC error"}}"#),
            http_response("502 Bad Gateway", "fixture upstream failure"),
            http_response("200 OK", r#"{"jsonrpc":"2.0","id":4,"result":{"tools":[{"name":"still-healthy","inputSchema":{}}]}}"#),
        ])
        .await;
        let outcome = timeout(Duration::from_secs(3), async {
            let tools = client.list_tools().await.unwrap();
            assert_eq!(tools[0].name, "healthy");
            assert!(client.pending.lock().unwrap().is_empty());
            let rpc_error = client.list_tools().await.unwrap_err();
            assert!(rpc_error.to_string().contains("fixture RPC error"));
            // JSON-RPC and background HTTP errors are both request-local.
            let error = client.list_tools().await.unwrap_err();
            assert!(
                format!("{error:#}").contains("502 Bad Gateway"),
                "{error:#}"
            );
            assert!(client.pending.lock().unwrap().is_empty());
            assert!(!client.outbound.is_closed());
            let later = client.list_tools().await.unwrap();
            assert_eq!(later[0].name, "still-healthy");
        })
        .await;
        server.abort();
        let _ = server.await;
        outcome.expect("HTTP failure and subsequent success must beat the 60s deadline");
        assert!(client.pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn http_response_read_failure_reaches_caller_without_request_timeout() {
        let (client, server) = http_fixture(vec![
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 20\r\nConnection: close\r\n\r\n{}".to_string(),
        ])
        .await;
        let outcome = timeout(Duration::from_secs(3), client.list_tools()).await;
        server.abort();
        let _ = server.await;
        let error = outcome
            .expect("truncated HTTP response must beat the 60s request deadline")
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("reading MCP HTTP response body"),
            "{error:#}"
        );
        assert!(client.pending.lock().unwrap().is_empty());
    }

    struct GatedFailure {
        fail_on_send: bool,
        started: Arc<Notify>,
        fail: Arc<Notify>,
        sends: Arc<AtomicU64>,
        dropped: Arc<Notify>,
    }

    impl Drop for GatedFailure {
        fn drop(&mut self) {
            self.dropped.notify_one();
        }
    }

    #[async_trait::async_trait]
    impl Transport for GatedFailure {
        async fn send(&mut self, _line: &str) -> Result<()> {
            self.sends.fetch_add(1, Ordering::Relaxed);
            self.started.notify_one();
            if self.fail_on_send {
                self.fail.notified().await;
                Err(anyhow!("fixture send failure").context("fixture outer context"))
            } else {
                Ok(())
            }
        }

        async fn recv(&mut self) -> Result<Option<String>> {
            if self.fail_on_send {
                std::future::pending().await
            } else {
                self.fail.notified().await;
                Err(anyhow!("fixture read failure").context("fixture outer context"))
            }
        }

        async fn close(&mut self) -> Result<()> {
            // A failed peer must not hold queued notification acknowledgments or
            // the I/O task forever while best-effort shutdown is attempted.
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn send_failure_drains_queued_and_cancelled_waiters_before_cleanup() {
        let started = Arc::new(Notify::new());
        let fail = Arc::new(Notify::new());
        let dropped = Arc::new(Notify::new());
        let sends = Arc::new(AtomicU64::new(0));
        let client = Arc::new(
            McpClient::new(Box::new(GatedFailure {
                fail_on_send: true,
                started: started.clone(),
                fail: fail.clone(),
                sends: sends.clone(),
                dropped: dropped.clone(),
            }))
            .with_timeout(Duration::from_secs(60)),
        );
        let first_client = client.clone();
        let first = tokio::spawn(async move { first_client.list_tools().await });
        timeout(Duration::from_secs(3), started.notified())
            .await
            .unwrap();
        let second_client = client.clone();
        let second = tokio::spawn(async move { second_client.list_tools().await });
        let cancelled_client = client.clone();
        let cancelled = tokio::spawn(async move { cancelled_client.list_tools().await });
        timeout(Duration::from_secs(3), async {
            while client.pending.lock().unwrap().len() != 3 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        cancelled.abort();
        let _ = cancelled.await;
        assert_eq!(client.pending.lock().unwrap().len(), 2);
        let (ack_tx, ack_rx) = oneshot::channel();
        assert!(client
            .outbound
            .send(Outgoing {
                line: r#"{"jsonrpc":"2.0","method":"notifications/test"}"#.to_string(),
                deadline: Instant::now() + client.request_timeout,
                request_id: None,
                ack: Some(ack_tx),
            })
            .is_ok());
        fail.notify_one();
        for request in [first, second] {
            let error = timeout(Duration::from_secs(3), request)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err();
            let message = format!("{error:#}");
            assert!(message.contains("fixture outer context"), "{message}");
            assert!(message.contains("fixture send failure"), "{message}");
        }
        assert!(timeout(Duration::from_secs(1), ack_rx)
            .await
            .unwrap()
            .is_err());
        assert!(client.pending.lock().unwrap().is_empty());
        assert!(client.outbound.is_closed());
        assert_eq!(
            sends.load(Ordering::Relaxed),
            1,
            "queued lines are never sent after failure"
        );
        timeout(Duration::from_secs(3), dropped.notified())
            .await
            .expect("transport cleanup is bounded");
    }

    #[tokio::test]
    async fn notification_send_failure_reaches_notification_and_pending_request() {
        let fail = Arc::new(Notify::new());
        fail.notify_one();
        let sends = Arc::new(AtomicU64::new(0));
        let client = McpClient::new(Box::new(GatedFailure {
            fail_on_send: true,
            started: Arc::new(Notify::new()),
            fail,
            sends: sends.clone(),
            dropped: Arc::new(Notify::new()),
        }))
        .with_timeout(Duration::from_secs(60));

        // Queue the notification first and register the request before the
        // single-threaded runtime can run the I/O task.
        let (notification, request) = timeout(Duration::from_secs(3), async {
            tokio::join!(
                biased;
                client.notify("notifications/initialized", None),
                client.list_tools(),
            )
        })
        .await
        .expect("both callers must receive the send failure promptly");

        let notification_error = notification.unwrap_err().to_string();
        let request_error = request.unwrap_err().to_string();
        assert_eq!(
            notification_error,
            "fixture outer context: fixture send failure"
        );
        assert_eq!(
            request_error,
            "MCP transport send failed: fixture outer context: fixture send failure"
        );
        assert!(client.pending.lock().unwrap().is_empty());
        assert!(client.outbound.is_closed());
        assert_eq!(sends.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn read_failure_reaches_pending_caller_with_original_context() {
        let started = Arc::new(Notify::new());
        let fail = Arc::new(Notify::new());
        let client = Arc::new(
            McpClient::new(Box::new(GatedFailure {
                fail_on_send: false,
                started: started.clone(),
                fail: fail.clone(),
                sends: Arc::new(AtomicU64::new(0)),
                dropped: Arc::new(Notify::new()),
            }))
            .with_timeout(Duration::from_secs(60)),
        );
        let request_client = client.clone();
        let request = tokio::spawn(async move { request_client.list_tools().await });
        timeout(Duration::from_secs(3), started.notified())
            .await
            .unwrap();
        fail.notify_one();
        let error = timeout(Duration::from_secs(3), request)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("MCP transport read failed"), "{message}");
        assert!(
            message.contains("fixture outer context: fixture read failure"),
            "{message}"
        );
        assert!(client.pending.lock().unwrap().is_empty());
        assert!(client.outbound.is_closed());
    }

    #[test]
    fn transport_failure_diagnostic_bounds_utf8_and_preserves_context() {
        let error = anyhow!("é".repeat(4096)).context("fixture outer context");
        let message = transport_error_message("send", &error);
        assert!(message.starts_with("MCP transport send failed: fixture outer context: é"));
        assert!(message.len() <= 4096);
        assert!(message.ends_with(" [error detail truncated]"));
    }

    #[test]
    fn oversized_text_result_is_capped_with_marker() {
        // One giant block + one that would follow it: the giant is cut at the
        // budget, a loud marker is appended, and later text is dropped.
        let giant = "x".repeat(MAX_TEXT_BYTES_PER_CALL + 1024);
        let blocks = vec![
            json!({ "type": "text", "text": giant }),
            json!({ "type": "text", "text": "after" }),
        ];
        let content = map_content("t", &blocks);
        let total: usize = content
            .iter()
            .filter_map(|c| c.as_text())
            .map(|t| t.len())
            .sum();
        assert!(
            total < MAX_TEXT_BYTES_PER_CALL + 256,
            "retained text must stay near the cap, got {total}"
        );
        assert!(
            content
                .iter()
                .filter_map(|c| c.as_text())
                .any(|t| t.contains("MCP result capped")),
            "cap marker present"
        );
        assert!(
            !content
                .iter()
                .filter_map(|c| c.as_text())
                .any(|t| t == "after"),
            "text after the cap is dropped"
        );
    }

    #[test]
    fn response_id_accepts_numeric_and_string_encoded_ids() {
        let numeric: Incoming = serde_json::from_str(r#"{"id": 7, "result": {}}"#).unwrap();
        assert_eq!(response_id(&numeric), Some(7));
        // Some servers echo the id back as a string.
        let string: Incoming = serde_json::from_str(r#"{"id": "7", "result": {}}"#).unwrap();
        assert_eq!(response_id(&string), Some(7));
    }

    #[test]
    fn response_id_rejects_unusable_ids() {
        let negative: Incoming = serde_json::from_str(r#"{"id": -7, "result": {}}"#).unwrap();
        assert_eq!(response_id(&negative), None);
        let junk: Incoming = serde_json::from_str(r#"{"id": "abc", "result": {}}"#).unwrap();
        assert_eq!(response_id(&junk), None);
        let null: Incoming = serde_json::from_str(r#"{"id": null, "result": {}}"#).unwrap();
        assert_eq!(response_id(&null), None);
        let missing: Incoming = serde_json::from_str(r#"{"result": {}}"#).unwrap();
        assert_eq!(response_id(&missing), None);
    }

    #[test]
    fn text_blocks_map_to_text_content() {
        let blocks = vec![
            json!({ "type": "text", "text": "hello" }),
            json!({ "type": "text", "text": "world" }),
        ];
        let content = map_content("t", &blocks);
        assert_eq!(content.len(), 2);
        assert_eq!(content[0].as_text(), Some("hello"));
        assert_eq!(content[1].as_text(), Some("world"));
    }

    #[test]
    fn image_block_is_preserved_as_image_content() {
        // OCEAN-48: image results must reach the model as a real image, not a
        // dropped placeholder.
        let blocks = vec![json!({
            "type": "image",
            "data": "aGVsbG8=",
            "mimeType": "image/png"
        })];
        let content = map_content("screenshot", &blocks);
        assert_eq!(content.len(), 1);
        match &content[0] {
            Content::Image { data, mime_type } => {
                assert_eq!(data, "aGVsbG8=");
                assert_eq!(mime_type, "image/png");
            }
            other => panic!("expected image content, got {other:?}"),
        }
    }

    #[test]
    fn image_without_mime_defaults_to_png() {
        let blocks = vec![json!({ "type": "image", "data": "Zm9v" })];
        let content = map_content("t", &blocks);
        match &content[0] {
            Content::Image { mime_type, .. } => assert_eq!(mime_type, "image/png"),
            other => panic!("expected image content, got {other:?}"),
        }
    }

    #[test]
    fn malformed_image_block_becomes_a_placeholder() {
        // Missing `data` → can't build an image; leave a breadcrumb, don't drop
        // silently.
        let blocks = vec![json!({ "type": "image", "mimeType": "image/png" })];
        let content = map_content("t", &blocks);
        assert_eq!(content.len(), 1);
        assert!(content[0]
            .as_text()
            .unwrap()
            .contains("image content omitted"));
    }

    #[test]
    fn image_block_builds_image_content_with_given_mime() {
        let block = json!({ "type": "image", "data": "aGVsbG8=", "mimeType": "image/webp" });
        match image_block(&block) {
            Some(Content::Image { data, mime_type }) => {
                assert_eq!(data, "aGVsbG8=");
                assert_eq!(mime_type, "image/webp");
            }
            other => panic!("expected image content, got {other:?}"),
        }
    }

    #[test]
    fn image_block_without_mime_defaults_to_png() {
        let block = json!({ "type": "image", "data": "Zm9v" });
        match image_block(&block) {
            Some(Content::Image { data, mime_type }) => {
                assert_eq!(data, "Zm9v");
                assert_eq!(mime_type, "image/png");
            }
            other => panic!("expected image content, got {other:?}"),
        }
    }

    #[test]
    fn image_block_without_data_is_none() {
        let block = json!({ "type": "image", "mimeType": "image/png" });
        assert!(image_block(&block).is_none());
    }

    #[test]
    fn unsupported_block_is_logged_placeholder_not_dropped() {
        // OCEAN-48: audio/resource have no Content variant; represent them with a
        // clear placeholder rather than silently dropping the call's output.
        let blocks = vec![
            json!({ "type": "audio", "data": "...", "mimeType": "audio/wav" }),
            json!({ "type": "text", "text": "caption" }),
        ];
        let content = map_content("t", &blocks);
        assert_eq!(content.len(), 2);
        assert!(content[0]
            .as_text()
            .unwrap()
            .contains("audio content omitted"));
        assert_eq!(content[1].as_text(), Some("caption"));
    }

    #[test]
    fn call_result_text_accessor_joins_only_text() {
        let res = McpCallResult {
            content: vec![
                Content::text("a"),
                Content::Image {
                    data: "x".into(),
                    mime_type: "image/png".into(),
                },
                Content::text("b"),
            ],
            is_error: false,
        };
        assert_eq!(res.text(), "a\nb");
    }

    /// A fake `Transport` whose `recv()` yields scripted inbound lines in order,
    /// then parks forever. `consumed` counts lines the I/O task routed so tests
    /// can await actual delivery before asserting on the signal's state.
    struct ScriptedInbound {
        lines: mpsc::UnboundedReceiver<String>,
        consumed: Arc<AtomicU64>,
    }

    #[async_trait::async_trait]
    impl Transport for ScriptedInbound {
        async fn send(&mut self, _line: &str) -> Result<()> {
            Ok(())
        }

        async fn recv(&mut self) -> Result<Option<String>> {
            match self.lines.recv().await {
                Some(line) => {
                    self.consumed.fetch_add(1, Ordering::Relaxed);
                    Ok(Some(line))
                }
                None => std::future::pending().await,
            }
        }

        async fn close(&mut self) -> Result<()> {
            Ok(())
        }
    }

    /// Build an `McpClient` over a [`ScriptedInbound`]: inbound lines are fed
    /// through the returned sender; `consumed` tracks how many the I/O task
    /// has routed.
    fn client_with_scripted_inbound() -> (McpClient, mpsc::UnboundedSender<String>, Arc<AtomicU64>)
    {
        let (tx, rx) = mpsc::unbounded_channel::<String>();
        let consumed = Arc::new(AtomicU64::new(0));
        let client = McpClient::new(Box::new(ScriptedInbound {
            lines: rx,
            consumed: consumed.clone(),
        }));
        (client, tx, consumed)
    }

    /// Wait until the I/O task has routed `want` scripted lines.
    async fn await_delivered(consumed: &AtomicU64, want: u64) {
        timeout(Duration::from_secs(3), async {
            while consumed.load(Ordering::Relaxed) < want {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("scripted inbound lines must reach the I/O task");
    }

    #[tokio::test]
    async fn tools_changed_signal_fires_on_tools_list_changed_notification() {
        let (client, lines, consumed) = client_with_scripted_inbound();
        let signal = client.tools_changed_signal();
        lines
            .send(r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#.to_string())
            .unwrap();
        await_delivered(&consumed, 1).await;
        // `notify_one` leaves a permit for waiters that subscribe late, so this
        // completes whether or not the watcher was already waiting.
        timeout(Duration::from_secs(1), signal.notified())
            .await
            .expect("tools/list_changed notification must fire tools_changed_signal");
    }

    #[tokio::test]
    async fn tools_changed_signal_ignores_other_notifications_responses_and_junk() {
        let (client, lines, consumed) = client_with_scripted_inbound();
        let signal = client.tools_changed_signal();
        lines
            .send(
                r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":1,"progress":50}}"#
                    .to_string(),
            )
            .unwrap();
        lines
            .send(r#"{"jsonrpc":"2.0","id":42,"result":{}}"#.to_string())
            .unwrap();
        lines.send("not-json".to_string()).unwrap();
        await_delivered(&consumed, 3).await;
        assert!(
            timeout(Duration::from_millis(100), signal.notified())
                .await
                .is_err(),
            "only notifications/tools/list_changed may fire tools_changed_signal"
        );
        // The connection is still live: a genuine list_changed still fires it,
        // so the silence above is the routing rule, not a dead fake.
        lines
            .send(r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#.to_string())
            .unwrap();
        await_delivered(&consumed, 4).await;
        timeout(Duration::from_secs(1), signal.notified())
            .await
            .expect("signal must still fire for a genuine list_changed");
    }
}
