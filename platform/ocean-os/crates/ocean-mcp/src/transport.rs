//! Transport abstraction for MCP. One trait, two implementations:
//! [`StdioTransport`] (spawn a child, speak newline-delimited JSON over its
//! stdio) and [`HttpTransport`] (the MCP streamable-HTTP transport). Both sit
//! behind the same trait so [`McpClient`](crate::client::McpClient) drives
//! either unchanged.
//!
//! The contract is line-oriented JSON: `send` writes exactly one JSON value;
//! `recv` returns the next complete JSON message. For stdio this is literal
//! newline framing; for HTTP each POST round-trip queues the JSON-RPC messages
//! from its response for `recv` to drain (see [`HttpTransport`]).

use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use eventsource_stream::Eventsource;
use futures_util::{Stream, StreamExt};
use reqwest::header::HeaderValue;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{AbortHandle, JoinHandle, JoinSet};

use crate::client::McpUnavailable;
use crate::jsonrpc::{parse_frame, Incoming};

/// Transport-level failures, modeled explicitly so callers can fail fast on a
/// connection problem instead of swallowing it as a generic warning. Today the
/// only non-stdio transport is HTTP, whose connect path is the motivating case:
/// a server we cannot reach must produce a hard error, not a logged shrug that
/// leaves the provider quietly toolless.
///
/// Implemented by hand (rather than via `thiserror`) so the crate keeps its
/// lean dependency set — there is exactly one variant today.
#[derive(Debug)]
pub enum McpTransportError {
    /// The HTTP transport could not establish a connection to the configured
    /// endpoint (DNS, refused, TLS, timeout, or — until the HTTP transport is
    /// fully built out — that it is not yet reachable). Carries the endpoint and
    /// the underlying reason for diagnostics.
    HttpConnectionFailed { endpoint: String, reason: String },
}

impl std::fmt::Display for McpTransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            McpTransportError::HttpConnectionFailed { endpoint, reason } => {
                write!(f, "MCP HTTP connection to `{endpoint}` failed: {reason}")
            }
        }
    }
}

impl std::error::Error for McpTransportError {}

/// Hard ceiling on a single MCP message or HTTP reply (including SSE framing).
/// MCP messages are
/// small — a tool result is the largest, and the agent loop caps those at 32 KB
/// downstream anyway. Without this bound, a buggy or hostile server (these are
/// third-party `npx` processes) could emit one newline-less multi-gigabyte line
/// and OOM the whole daemon, which is shared across every session. A message
/// past this cap fails the read, which folds into the non-fatal provider path.
const MAX_MESSAGE_BYTES: u64 = 16 * 1024 * 1024;

/// Check before retaining a chunk, including before the SSE parser can buffer it.
fn check_response_size(size: u64) -> Result<()> {
    if size > MAX_MESSAGE_BYTES {
        bail!("MCP HTTP response exceeds {MAX_MESSAGE_BYTES} bytes");
    }
    Ok(())
}

async fn read_http_body(mut response: reqwest::Response) -> Result<String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .context("reading MCP HTTP response body")?
    {
        check_response_size(bytes.len() as u64 + chunk.len() as u64)?;
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).context("MCP HTTP response body was not valid UTF-8")
}

/// End of the first line in `bytes` (the position just past its LF, CR or
/// CRLF). None when `bytes` holds no complete line. A CR in the last position
/// is not a line end: the LF that would turn it into a CRLF may be the first
/// byte of the next chunk.
fn first_line_end(bytes: &[u8]) -> Option<usize> {
    match bytes.iter().position(|&b| b == b'\n' || b == b'\r')? {
        at if bytes[at] == b'\n' => Some(at + 1),
        // CR LF is one line end; a CR followed by anything else ends the line
        // by itself, at the CR.
        at if bytes.get(at + 1) == Some(&b'\n') => Some(at + 2),
        at if at + 1 == bytes.len() => None,
        at => Some(at + 1),
    }
}

/// Forwards only complete SSE lines, holding an unfinished line until its end
/// of line arrives. `eventsource-stream` reparses its whole retained buffer on
/// every chunk and keeps an unterminated line forever, so a long `data:` line
/// arriving in many chunks is rescanned from its start each time (quadratic in
/// the line length, on the runtime's worker thread). Each line reaches that
/// parser once, complete, so its buffer never holds a partial line.
///
/// Line ends follow the SSE grammar: LF, CR or CRLF, whichever comes first. A CR
/// in the last position of a chunk is not a line end yet — the LF that would
/// make it a CRLF may be the first byte of the next chunk — so it is held with
/// the line until the next chunk's first byte settles it. At end of stream that
/// CR is a line end on its own.
///
/// Each item carries the lines one upstream chunk settles; concatenated, the
/// items are every byte through the last line end, and nothing after it. An
/// unfinished line at end of stream is dropped, as the SSE parser would drop it.
struct CompleteLines<S> {
    stream: S,
    /// Start of the unfinished line still in progress, none of it parsed yet.
    partial: Vec<u8>,
    /// `partial` ends in a CR that may be the first byte of a CRLF. A CR alone
    /// ends a line, but CR LF is a single line end, so the CR is held until the
    /// next chunk's first byte settles which it is.
    pending_cr: bool,
    /// The upstream stream ended and the held line was released or dropped.
    done: bool,
}

impl<S> CompleteLines<S> {
    fn new(stream: S) -> Self {
        Self {
            stream,
            partial: Vec::new(),
            pending_cr: false,
            done: false,
        }
    }

    /// Settle the lines in `bytes`. The complete prefix, with the line held
    /// before it, goes to `ready`; the unfinished tail is kept as the line in
    /// progress. Nothing is ready when no line ends.
    fn split_complete(&mut self, bytes: &[u8], ready: &mut Vec<u8>) -> bool {
        let mut finished = 0;
        let mut line_ended = false;
        // The held CR ends its line either way; only a following LF joins it.
        if self.pending_cr {
            if let Some(first) = bytes.first() {
                self.pending_cr = false;
                line_ended = true;
                if *first == b'\n' {
                    finished = 1;
                }
            }
        }
        while let Some(end) = first_line_end(&bytes[finished..]) {
            finished += end;
            line_ended = true;
        }
        // A trailing CR is never consumed above: hold it for the next chunk.
        if bytes.last() == Some(&b'\r') {
            self.pending_cr = true;
        }
        if !line_ended {
            self.partial.extend_from_slice(bytes);
            return false;
        }
        ready.extend_from_slice(&self.partial);
        self.partial.clear();
        ready.extend_from_slice(&bytes[..finished]);
        self.partial.extend_from_slice(&bytes[finished..]);
        true
    }
    /// End of stream. A held CR ends its line, which is complete and released;
    /// any other unfinished line is dropped, as the SSE parser would drop it.
    fn finish(&mut self, ready: &mut Vec<u8>) -> bool {
        let complete = std::mem::take(&mut self.pending_cr);
        if !complete {
            self.partial.clear();
            return false;
        }
        ready.extend_from_slice(&self.partial);
        self.partial.clear();
        true
    }
}

impl<S, B, E> Stream for CompleteLines<S>
where
    S: Stream<Item = Result<B, E>> + Unpin,
    B: AsRef<[u8]>,
{
    type Item = Result<Vec<u8>, E>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        if this.done {
            return Poll::Ready(None);
        }
        let mut ready = Vec::new();
        loop {
            match Pin::new(&mut this.stream).poll_next(cx) {
                Poll::Ready(Some(Ok(chunk))) => {
                    if this.split_complete(chunk.as_ref(), &mut ready) {
                        return Poll::Ready(Some(Ok(ready)));
                    }
                }
                Poll::Ready(Some(Err(error))) => return Poll::Ready(Some(Err(error))),
                Poll::Ready(None) => {
                    // A line the final CR completed is released once; an
                    // unfinished line is dropped, as the SSE parser would.
                    this.done = true;
                    if !this.finish(&mut ready) {
                        return Poll::Ready(None);
                    }
                    return Poll::Ready(Some(Ok(ready)));
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

/// A bidirectional line-delimited JSON channel to an MCP server.
#[async_trait]
pub trait Transport: Send + Sync {
    /// Write one JSON line (the impl appends the newline).
    async fn send(&mut self, json_line: &str) -> Result<()>;
    /// Submit a line with a bound for transports that perform background I/O.
    async fn send_with_timeout(&mut self, json_line: &str, _timeout: Duration) -> Result<()> {
        self.send(json_line).await
    }
    /// Submit a line and acknowledge completion, not just submission.
    /// Background transports transfer the sender to their tracked I/O task and
    /// drop the work when the receiver is gone.
    async fn send_with_ack(
        &mut self,
        json_line: &str,
        timeout: Duration,
        ack: oneshot::Sender<Result<()>>,
    ) -> Result<()> {
        let result = self.send_with_timeout(json_line, timeout).await;
        let acknowledgement = result
            .as_ref()
            .map(|_| ())
            .map_err(|error| McpUnavailable(format!("{error:#}")).into());
        let _ = ack.send(acknowledgement);
        result
    }
    /// Read the next JSON line. `Ok(None)` means the peer closed the stream
    /// (EOF) — i.e. the server exited.
    async fn recv(&mut self) -> Result<Option<String>>;
    /// The handshake settled on this protocol version. With `listen` the server
    /// announces changes to its tools.
    fn negotiated(&mut self, _version: &str, _listen: bool) {}
    /// Best-effort shutdown. For stdio: close stdin, then terminate the child.
    async fn close(&mut self) -> Result<()>;
}

/// stdio transport: spawns the MCP server as a child process and speaks
/// newline-delimited JSON over its stdin/stdout. The child's stderr is
/// inherited so its logs surface in the daemon's terminal (the MCP spec
/// reserves stderr for server logging).
pub struct StdioTransport {
    child: Child,
    /// Lines for the task that owns stdin. A server busy with one call may not
    /// read for minutes, and meanwhile its answers must still be taken.
    lines: mpsc::UnboundedSender<StdioLine>,
    /// That task. It ends early only when the server no longer takes input.
    writer: JoinHandle<()>,
    stdout: BufReader<ChildStdout>,
    /// Bytes consumed from stdout that don't yet form a complete line. Persisted
    /// across `recv` calls: `read_until` is NOT cancellation-safe, and the I/O
    /// task drives `recv` inside a `select!` that drops the read future whenever
    /// an outbound send wins. With a local buffer those already-consumed partial
    /// bytes would be lost, tearing the next JSON frame and hanging the request
    /// that owned the response. Keeping the partial line here lets the next
    /// `recv` resume exactly where the cancelled one left off.
    pending: Vec<u8>,
}

type StdioLine = (String, Option<oneshot::Sender<Result<()>>>);

async fn write_lines(mut stdin: ChildStdin, mut lines: mpsc::UnboundedReceiver<StdioLine>) {
    while let Some((mut line, ack)) = lines.recv().await {
        line.push('\n');
        let written = async {
            stdin.write_all(line.as_bytes()).await?;
            stdin.flush().await
        };
        let result = written
            .await
            .map_err(|e| McpUnavailable(format!("MCP stdio write failed: {e}")).into());
        let failed = result.is_err();
        if let Some(ack) = ack {
            let _ = ack.send(result);
        }
        if failed {
            return;
        }
    }
}

/// Pop the first complete line (up to and including the next `\n`) out of
/// `pending`, trimming the trailing `\r?\n`. Returns `None` when no newline is
/// buffered yet (caller reads more). Pure over the buffer so the resume-after-
/// cancellation behavior is unit-testable without spawning a process.
fn try_take_line(pending: &mut Vec<u8>) -> Option<Result<String>> {
    let pos = pending.iter().position(|&b| b == b'\n')?;
    let mut line: Vec<u8> = pending.drain(..=pos).collect();
    while line.last() == Some(&b'\n') || line.last() == Some(&b'\r') {
        line.pop();
    }
    Some(String::from_utf8(line).context("MCP server sent invalid UTF-8"))
}

impl StdioTransport {
    /// Spawn `command` with `args` and `env` (each `(name, value)` set on the
    /// child only). The parent environment is inherited so the server can see
    /// PATH etc.; the explicit `env` entries are the secrets resolved by name
    /// from the daemon's process env — they are NOT logged here.
    pub fn spawn(command: &str, args: &[String], env: &[(String, String)]) -> Result<Self> {
        Self::spawn_with_scope(command, args, env, None)
    }

    pub(crate) fn spawn_with_scope(
        command: &str,
        args: &[String],
        env: &[(String, String)],
        project: Option<&std::path::Path>,
    ) -> Result<Self> {
        let mut cmd = tokio::process::Command::new(command);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);

        if let Some(root) = project {
            cmd.current_dir(root).env_clear().stderr(Stdio::null());
        }

        let mut child = cmd
            .envs(env.iter().cloned())
            .spawn()
            .with_context(|| match project {
                Some(_) => "spawn project MCP server".into(),
                None => format!("spawn MCP server `{command}`"),
            })?;

        let stdin = child.stdin.take().context("MCP child stdin not captured")?;
        let stdout = child
            .stdout
            .take()
            .context("MCP child stdout not captured")?;

        let (lines, queued) = mpsc::unbounded_channel();
        Ok(Self {
            child,
            lines,
            writer: tokio::spawn(write_lines(stdin, queued)),
            stdout: BufReader::new(stdout),
            pending: Vec::new(),
        })
    }

    fn queue(&self, json_line: &str, ack: Option<oneshot::Sender<Result<()>>>) -> Result<()> {
        self.lines
            .send((json_line.to_owned(), ack))
            .ok()
            .context("MCP server takes no more input")
    }
}

#[async_trait]
impl Transport for StdioTransport {
    async fn send(&mut self, json_line: &str) -> Result<()> {
        self.queue(json_line, None)
    }

    async fn send_with_ack(
        &mut self,
        json_line: &str,
        _timeout: Duration,
        ack: oneshot::Sender<Result<()>>,
    ) -> Result<()> {
        self.queue(json_line, Some(ack))
    }

    async fn recv(&mut self) -> Result<Option<String>> {
        loop {
            // A complete line already buffered (possibly the tail of a previous
            // read that also pulled in the start of this one)? Hand it back.
            if let Some(line) = try_take_line(&mut self.pending) {
                return Ok(Some(line?));
            }
            // Bound total buffered bytes BEFORE reading more: a server that never
            // sends a newline can't make us allocate without limit. Checked on
            // `pending` (not a single read's count) so the cap holds across the
            // partial reads a cancelled recv may have accumulated.
            if self.pending.len() as u64 > MAX_MESSAGE_BYTES {
                bail!("MCP server message exceeded {MAX_MESSAGE_BYTES} bytes; dropping connection");
            }
            // Append more bytes onto the PERSISTENT buffer. `read_until` is not
            // cancellation-safe, but because it appends into `self.pending`, a
            // drop of this future (the io-task select! choosing an outbound send)
            // leaves the consumed bytes in place for the next `recv` to resume.
            let cap = (MAX_MESSAGE_BYTES + 1).saturating_sub(self.pending.len() as u64);
            let mut limited = (&mut self.stdout).take(cap);
            let n = tokio::select! {
                // What the server still said comes before the end of its input.
                biased;
                read = limited.read_until(b'\n', &mut self.pending) => read?,
                _ = &mut self.writer => bail!("MCP server takes no more input"),
            };
            if n == 0 {
                // EOF. Surface a trailing newline-less line once, then None.
                if self.pending.is_empty() {
                    return Ok(None);
                }
                let mut line = std::mem::take(&mut self.pending);
                while line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(Some(
                    String::from_utf8(line).context("MCP server sent invalid UTF-8")?,
                ));
            }
            // Loop: either a newline arrived (top extracts the line) or we read
            // more partial bytes / hit the cap (top bails).
        }
    }

    async fn close(&mut self) -> Result<()> {
        self.child
            .kill()
            .await
            .context("terminate and reap MCP child")
    }
}

/// Streamable-HTTP transport (MCP spec `2025-06-18`, the "Streamable HTTP"
/// transport). It speaks the same line-oriented JSON contract as
/// [`StdioTransport`] so [`McpClient`](crate::client::McpClient) drives it
/// unchanged: `send` writes one JSON-RPC message, `recv` yields the next.
///
/// ## How the line contract maps onto HTTP
///
/// The wire is request/response, not a long-lived duplex pipe, so we bridge it
/// to the trait's streaming shape with an internal inbound queue:
///
/// - `send(line)` starts a background POST of the JSON-RPC message with
///   `Accept: application/json, text/event-stream`. Per spec the server answers
///   a request with **either** a single `application/json` body **or** a
///   `text/event-stream` (SSE) carrying one or more JSON-RPC messages. Either
///   way, every JSON-RPC message in the response is pushed onto the inbound
///   queue. A notification/response we send gets `202 Accepted` with no body —
///   nothing is queued, matching stdio (where a notification draws no reply).
///   Send acknowledges submission, not the round trip. `send_with_ack` reports
///   how the POST ended: a failure, or a reply that ended without the answer,
///   is an error for that caller alone. Without an ack a failure is logged. Each
///   POST is bounded by the caller's time limit and aborted when that caller is
///   gone, and all remaining POSTs are aborted on close or drop.
/// - `recv()` pops the next queued message. `Ok(None)` means the transport was
///   closed (the client's I/O task is shutting down).
/// - When the server announces changes to its tools, one GET stream stays open
///   for them after the handshake. A server without such a stream says 405.
///
/// ## Redirects
///
/// Followed only within the configured origin, and never with a login in the
/// address: arguments, the session id and the login are for that server alone.
///
/// ## Session id
///
/// The server **MAY** assign an `Mcp-Session-Id` on the `initialize` response.
/// If it does, we capture it and echo it on every subsequent request, as the
/// spec requires, next to the negotiated `MCP-Protocol-Version`. A `404` to a
/// request carrying a session id means the session was terminated server-side;
/// it fails with [`SessionEnded`], and the client opens a new session.
#[derive(Debug)]
pub struct HttpTransport {
    poster: HttpPoster,
    inbound_rx: mpsc::UnboundedReceiver<String>,
    posts: JoinSet<()>,
    /// The task that keeps the GET stream of the current session open.
    listener: Option<AbortHandle>,
}

#[derive(Clone, Debug)]
struct HttpPoster {
    client: reqwest::Client,
    endpoint: reqwest::Url,
    session: Arc<Mutex<Session>>,
    inbound_tx: mpsc::UnboundedSender<String>,
}

/// What the handshake settled for all later requests.
#[derive(Clone, Debug, Default)]
struct Session {
    id: Option<String>,
    version: Option<String>,
    listen: bool,
}

/// How much longer to read a reply that has already given the answer. Most
/// servers end it at once, and reading to the end keeps the connection usable.
const ANSWERED_GRACE: Duration = Duration::from_secs(2);

/// Waits between two attempts to open the GET stream: doubling, and starting
/// over after a stream that held for a while.
const LISTEN_RETRY_MIN: Duration = Duration::from_secs(1);
const LISTEN_RETRY_MAX: Duration = Duration::from_secs(300);
const LISTEN_STEADY: Duration = Duration::from_secs(30);

impl HttpTransport {
    /// Construct a streamable-HTTP transport for `endpoint`. Validates the URL is
    /// non-empty and well-formed; a malformed/empty endpoint is a typed
    /// [`McpTransportError::HttpConnectionFailed`] so the provider fails fast
    /// rather than silently contributing no tools. Reachability of the server
    /// itself is proven by the `initialize` handshake the client runs next — a
    /// dead endpoint surfaces there as a POST error, which folds into the
    /// provider's unavailable path.
    pub async fn connect(endpoint: &str) -> Result<Self, McpTransportError> {
        Self::connect_with_redirects(endpoint, true).await
    }

    pub(crate) async fn connect_with_redirects(
        endpoint: &str,
        allow_redirects: bool,
    ) -> Result<Self, McpTransportError> {
        let endpoint = endpoint.trim().to_string();
        if endpoint.is_empty() {
            return Err(McpTransportError::HttpConnectionFailed {
                endpoint,
                reason: "no endpoint URL configured".to_string(),
            });
        }
        // Reject anything that isn't an http(s) URL up front, with the same typed
        // error — a `command`-style value (e.g. `npx`) in an http server entry is
        // a config mistake we want to name loudly, not POST to.
        if !(endpoint.starts_with("http://") || endpoint.starts_with("https://")) {
            return Err(McpTransportError::HttpConnectionFailed {
                endpoint: endpoint.clone(),
                reason: "endpoint must be an http:// or https:// URL".to_string(),
            });
        }

        let failed = |reason: String| McpTransportError::HttpConnectionFailed {
            endpoint: endpoint.clone(),
            reason,
        };
        let url = reqwest::Url::parse(&endpoint)
            .map_err(|e| failed(format!("endpoint is not a valid URL: {e}")))?;
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .redirect(redirect_policy(&url, allow_redirects))
            .build()
            .map_err(|e| failed(format!("could not build HTTP client: {e}")))?;

        let (inbound_tx, inbound_rx) = mpsc::unbounded_channel();
        Ok(Self {
            poster: HttpPoster {
                client,
                endpoint: url,
                session: Arc::default(),
                inbound_tx,
            },
            inbound_rx,
            posts: JoinSet::new(),
            listener: None,
        })
    }

    fn spawn_post(
        &mut self,
        json_line: &str,
        timeout: Duration,
        ack: Option<oneshot::Sender<Result<()>>>,
    ) {
        // Reap finished tasks; JoinSet aborts any remaining POSTs on drop.
        while self.posts.try_join_next().is_some() {}
        let poster = self.poster.clone();
        let line = json_line.to_owned();
        let sent = serde_json::from_str::<Incoming>(json_line).ok();
        let handshake_ends = sent.as_ref().and_then(|sent| sent.method.as_deref())
            == Some("notifications/initialized");
        let task = self.posts.spawn(async move {
            let post = async {
                let answered = tokio::time::timeout(timeout, poster.post_line(&line))
                    .await
                    .unwrap_or_else(|error| {
                        Err(anyhow::Error::new(error).context("MCP HTTP POST timed out"))
                    })?;
                let is_request =
                    sent.is_some_and(|sent| sent.id.is_some() && sent.method.is_some());
                if is_request && !answered {
                    return Err(McpUnavailable(
                        "MCP server ended its reply without an answer; the request may have run"
                            .into(),
                    )
                    .into());
                }
                Ok(())
            };
            let accepted = match ack {
                Some(mut ack) => {
                    let result = tokio::select! {
                        // Whoever waited for this is gone.
                        _ = ack.closed() => return,
                        result = post => result,
                    };
                    let accepted = result.is_ok();
                    let _ = ack.send(result);
                    accepted
                }
                None => {
                    let result = post.await;
                    if let Err(error) = &result {
                        tracing::warn!(error = %format!("{error:#}"), "MCP HTTP POST failed");
                    }
                    result.is_ok()
                }
            };
            if handshake_ends && accepted && poster.session().listen {
                poster.listen().await;
            }
        });
        if handshake_ends {
            if let Some(previous) = self.listener.replace(task) {
                previous.abort();
            }
        }
    }
}

/// See the redirect rules on [`HttpTransport`].
fn redirect_policy(endpoint: &reqwest::Url, allow: bool) -> reqwest::redirect::Policy {
    use reqwest::redirect::Policy;
    let login = !endpoint.username().is_empty() || endpoint.password().is_some();
    if login || !allow {
        return Policy::none();
    }
    let origin = endpoint.origin();
    Policy::custom(move |attempt| {
        if attempt.previous().len() > 10 {
            attempt.error("too many redirects")
        } else if attempt.url().origin() == origin {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

/// An address without the parts that may hold a login.
fn public_address(url: &reqwest::Url) -> String {
    format!("{}{}", url.origin().ascii_serialization(), url.path())
}

/// The server no longer knows the session this request belonged to, so it did
/// not run the request.
#[derive(Debug)]
pub(crate) struct SessionEnded;

impl std::fmt::Display for SessionEnded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the MCP server ended the session")
    }
}

impl std::error::Error for SessionEnded {}

#[derive(Debug)]
struct HttpResponseStatus(reqwest::StatusCode);

impl std::fmt::Display for HttpResponseStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MCP HTTP request failed with status {}", self.0)
    }
}

pub(crate) fn http_failure_status(error: &anyhow::Error) -> Option<i64> {
    if let Some(status) = error.downcast_ref::<HttpResponseStatus>() {
        return Some(i64::from(status.0.as_u16()));
    }
    (error.is::<tokio::time::error::Elapsed>()
        || error
            .downcast_ref::<reqwest::Error>()
            .is_some_and(|e| e.is_connect() || e.is_timeout() || e.is_body()))
    .then_some(503)
}

impl HttpPoster {
    fn session(&self) -> Session {
        self.session.lock().unwrap().clone()
    }

    /// Give a request the marks of the session it belongs to.
    fn in_session(
        &self,
        mut request: reqwest::RequestBuilder,
        session: &Session,
    ) -> reqwest::RequestBuilder {
        if let Some(id) = &session.id {
            request = request.header("Mcp-Session-Id", id);
        }
        if let Some(version) = &session.version {
            request = request.header("MCP-Protocol-Version", version);
        }
        request
    }

    /// POST one JSON-RPC line and route every JSON-RPC message in the response
    /// onto the inbound queue. Handles both response shapes the spec permits:
    /// a single `application/json` body, or a `text/event-stream` (SSE) of one
    /// or more messages. True when one of them answers this line.
    async fn post_line(&self, line: &str) -> Result<bool> {
        let sent = serde_json::from_str::<Incoming>(line).ok();
        let opens_session =
            sent.as_ref().and_then(|sent| sent.method.as_deref()) == Some("initialize");
        let id = sent.and_then(|sent| sent.id).and_then(|id| id.as_u64());
        // Only an answer ends the wait for one; other messages come before it.
        let answers = |frame: &str| {
            id.is_some_and(|id| {
                parse_frame(frame).is_ok_and(|messages| {
                    messages
                        .iter()
                        .any(|message| message.is_response() && message.matches_id(id))
                })
            })
        };
        let session = if opens_session {
            Session::default()
        } else {
            self.session()
        };

        let resp = self
            .in_session(self.client.post(self.endpoint.clone()), &session)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(
                reqwest::header::ACCEPT,
                "application/json, text/event-stream",
            )
            .body(line.to_string())
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .with_context(|| {
                format!("POST to MCP endpoint `{}`", public_address(&self.endpoint))
            })?;

        let status = resp.status();

        if status == reqwest::StatusCode::NOT_FOUND && session.id.is_some() {
            return Err(anyhow::Error::new(SessionEnded).context(HttpResponseStatus(status)));
        }
        if status.is_redirection() {
            let target = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|target| self.endpoint.join(target.to_str().ok()?).ok())
                .map_or_else(|| "another address".into(), |url| public_address(&url));
            return Err(anyhow::anyhow!(
                "it redirects to {target}, which Ocean does not follow; if that is the right \
                 server, configure its address"
            )
            .context(HttpResponseStatus(status)));
        }
        if let Some(length) = resp.content_length() {
            check_response_size(length).map_err(|error| {
                if status.is_success() {
                    error
                } else {
                    error.context(HttpResponseStatus(status))
                }
            })?;
        }
        if !status.is_success() {
            let body = read_http_body(resp)
                .await
                .with_context(|| HttpResponseStatus(status))?;
            return Err(anyhow::anyhow!("{body}").context(HttpResponseStatus(status)));
        }

        if opens_session {
            *self.session.lock().unwrap() = Session {
                id: resp
                    .headers()
                    .get("Mcp-Session-Id")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string),
                ..Session::default()
            };
        }

        // `202 Accepted` (no content) is the spec's answer to a notification or a
        // response we sent — nothing to queue.
        if status == reqwest::StatusCode::ACCEPTED {
            return Ok(false);
        }

        if !is_event_stream(&resp) {
            // Single JSON body (the common case for a stateless server).
            let body = read_http_body(resp).await?;
            let answered = answers(&body);
            if !body.trim().is_empty() {
                let _ = self.inbound_tx.send(body);
            }
            return Ok(answered);
        }

        // SSE: each `data:` event is one JSON-RPC message. The stream ends
        // when the server closes it after sending the request's response.
        // Bound the entire reply, not just completed events: the parser
        // buffers partial lines/events internally. Completed events are
        // delivered immediately, without waiting for the stream to close.
        let mut events = sse_events(resp, Arc::default());
        let mut answered = false;
        loop {
            let event = if answered {
                match tokio::time::timeout(ANSWERED_GRACE, events.next()).await {
                    Ok(Some(Ok(event))) => event,
                    // Nothing after the answer can change it.
                    _ => break,
                }
            } else {
                match events.next().await {
                    Some(event) => event?,
                    None => break,
                }
            };
            answered = answered || answers(&event.data);
            // Drop only if the client (and its inbound queue) is gone.
            if !self.deliver(event.data) {
                break;
            }
        }
        Ok(answered)
    }

    /// Queue one SSE event for the client. False when the client is gone.
    fn deliver(&self, data: String) -> bool {
        data.trim().is_empty() || self.inbound_tx.send(data).is_ok()
    }

    /// Keep the GET stream of this session open, on which the server announces
    /// changes. Ends when the server offers none or ended the session; the next
    /// request then finds that out for itself.
    async fn listen(&self) {
        let mut last_event = None;
        let mut wait = LISTEN_RETRY_MIN;
        loop {
            let opened = Instant::now();
            match self.listen_once(&mut last_event).await {
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    tracing::debug!(error = %format!("{error:#}"), "MCP event stream broke off")
                }
            }
            if opened.elapsed() >= LISTEN_STEADY {
                wait = LISTEN_RETRY_MIN;
            }
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(LISTEN_RETRY_MAX);
        }
    }

    /// One GET stream, from its start to its end. False when the server has
    /// none to offer.
    async fn listen_once(&self, last_event: &mut Option<HeaderValue>) -> Result<bool> {
        let mut request = self
            .in_session(self.client.get(self.endpoint.clone()), &self.session())
            .header(reqwest::header::ACCEPT, "text/event-stream");
        if let Some(id) = last_event.clone() {
            // The server may send what we missed since then.
            request = request.header("Last-Event-ID", id);
        }
        let resp = request.send().await.map_err(reqwest::Error::without_url)?;
        let status = resp.status();
        if status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            bail!(HttpResponseStatus(status));
        }
        if !status.is_success() || !is_event_stream(&resp) {
            tracing::debug!(%status, "MCP server offers no event stream");
            return Ok(false);
        }
        // This stream has no end, so the limit is on what one event may hold.
        let received = Arc::new(AtomicU64::new(0));
        let mut events = sse_events(resp, received.clone());
        while let Some(event) = events.next().await {
            let event = event?;
            received.store(0, Ordering::Relaxed);
            if !event.id.is_empty() {
                *last_event = HeaderValue::from_str(&event.id).ok();
            }
            if !self.deliver(event.data) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn is_event_stream(resp: &reqwest::Response) -> bool {
    resp.headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_lowercase().contains("text/event-stream"))
}

/// The events of an SSE reply. `received` counts its bytes; at the message limit
/// the stream fails, unless the reader sets the count back.
fn sse_events(
    resp: reqwest::Response,
    received: Arc<AtomicU64>,
) -> impl Stream<Item = Result<eventsource_stream::Event>> + Unpin {
    let bounded = resp.bytes_stream().map(move |chunk| {
        let chunk = chunk.context("reading MCP SSE response body")?;
        let size = chunk.len() as u64;
        check_response_size(received.fetch_add(size, Ordering::Relaxed) + size)?;
        Ok::<_, anyhow::Error>(chunk)
    });
    CompleteLines::new(bounded)
        .eventsource()
        .map(|event| event.context("reading MCP SSE event"))
}

#[async_trait]
impl Transport for HttpTransport {
    async fn send(&mut self, json_line: &str) -> Result<()> {
        self.send_with_timeout(json_line, Duration::from_secs(30))
            .await
    }

    async fn send_with_timeout(&mut self, json_line: &str, timeout: Duration) -> Result<()> {
        self.spawn_post(json_line, timeout, None);
        Ok(())
    }

    async fn send_with_ack(
        &mut self,
        json_line: &str,
        timeout: Duration,
        ack: oneshot::Sender<Result<()>>,
    ) -> Result<()> {
        self.spawn_post(json_line, timeout, Some(ack));
        Ok(())
    }

    async fn recv(&mut self) -> Result<Option<String>> {
        // Yield the next message a prior POST queued. `None` once the channel is
        // empty AND closed — i.e. the transport is being torn down.
        Ok(self.inbound_rx.recv().await)
    }

    fn negotiated(&mut self, version: &str, listen: bool) {
        let mut session = self.poster.session.lock().unwrap();
        session.version = Some(version.to_string());
        session.listen = listen;
    }

    async fn close(&mut self) -> Result<()> {
        // Best-effort: tell the server to drop the session (spec: HTTP DELETE
        // with the session id). Failure is ignored — the connection is going
        // away regardless.
        self.posts.abort_all();
        let session = self.poster.session();
        if session.id.is_some() {
            let request = self.poster.client.delete(self.poster.endpoint.clone());
            let _ = self
                .poster
                .in_session(request, &session)
                .timeout(Duration::from_secs(5))
                .send()
                .await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[cfg(unix)]
    #[tokio::test]
    async fn project_stdio_clears_environment_and_reaps_child() {
        let root = std::env::current_dir().unwrap();
        let args = [
            "-c".to_owned(),
            r#"printf '%s|%s|%s\n' "$PWD" "$SCOPED" "${CARGO_HOME-unset}"; while read -r line; do :; done"#.to_owned(),
        ];
        let mut transport = StdioTransport::spawn_with_scope(
            "/bin/sh",
            &args,
            &[("SCOPED".into(), "fixture".into())],
            Some(&root),
        )
        .unwrap();
        let frame = tokio::time::timeout(Duration::from_secs(2), transport.recv())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(frame, format!("{}|fixture|unset", root.display()));
        let pid = transport.child.id().unwrap().to_string();
        let (cancel, stopped) = tokio::sync::oneshot::channel();
        let (_client, io) = crate::client::McpClient::start(Box::new(transport), async {
            let _ = stopped.await;
        });
        cancel.send(()).unwrap();
        io.await.unwrap().unwrap();
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", "kill -0 \"$1\" 2>/dev/null", "sh", &pid])
            .status()
            .unwrap();
        assert!(!status.success());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_server_that_does_not_read_is_still_heard() {
        // More than a pipe holds, to a server that never reads and then speaks.
        let args = ["-c".into(), "sleep 0.2; echo '{}'; sleep 60".into()];
        let mut transport = StdioTransport::spawn("/bin/sh", &args, &[]).unwrap();
        let heard = tokio::time::timeout(Duration::from_secs(10), async {
            transport.send(&"x".repeat(1024 * 1024)).await.unwrap();
            transport.recv().await.unwrap()
        });
        assert_eq!(heard.await.unwrap().as_deref(), Some("{}"));
        transport.close().await.unwrap();
    }

    #[test]
    fn http_failure_status_uses_transport_metadata() {
        for status in [
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            reqwest::StatusCode::UNAUTHORIZED,
            reqwest::StatusCode::SERVICE_UNAVAILABLE,
        ] {
            let error = anyhow::anyhow!("fixture response").context(HttpResponseStatus(status));
            assert_eq!(
                http_failure_status(&error),
                Some(i64::from(status.as_u16()))
            );
        }
        assert_eq!(
            http_failure_status(&anyhow::anyhow!("fixture message says 503")),
            None
        );
    }

    #[derive(Clone)]
    struct InitializeFixture {
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
        listed: Arc<std::sync::atomic::AtomicUsize>,
        status: axum::http::StatusCode,
    }

    async fn initialized_fixture(
        status: axum::http::StatusCode,
    ) -> (
        crate::client::McpClient,
        InitializeFixture,
        tokio::task::JoinHandle<()>,
    ) {
        use axum::{extract::State, response::IntoResponse, routing::post, Json, Router};
        use serde_json::{json, Value};
        async fn handle(
            State(state): State<InitializeFixture>,
            Json(req): Json<Value>,
        ) -> axum::response::Response {
            match req["method"].as_str().unwrap() {
                "initialize" => Json(json!({"jsonrpc":"2.0","id":req["id"],"result":{"protocolVersion":"2025-06-18","serverInfo":{"name":"fixture"}}})).into_response(),
                "notifications/initialized" => {
                    state.entered.notify_one();
                    state.release.notified().await;
                    if state.status == axum::http::StatusCode::BAD_GATEWAY {
                        (state.status, vec![0xff_u8]).into_response()
                    } else {
                        state.status.into_response()
                    }
                }
                "tools/list" => {
                    state.listed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Json(json!({"jsonrpc":"2.0","id":req["id"],"result":{"tools":[]}})).into_response()
                }
                _ => axum::http::StatusCode::BAD_REQUEST.into_response(),
            }
        }
        let state = InitializeFixture {
            entered: Arc::new(tokio::sync::Notify::new()),
            release: Arc::new(tokio::sync::Notify::new()),
            listed: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            status,
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/mcp", post(handle))
            .with_state(state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut transport = HttpTransport::connect(&format!("http://{addr}/mcp"))
            .await
            .unwrap();
        transport.poster.client = reqwest::Client::builder().no_proxy().build().unwrap();
        (
            crate::client::McpClient::new(Box::new(transport)).with_timeout(Duration::from_secs(2)),
            state,
            server,
        )
    }

    #[tokio::test]
    async fn http_initialized_waits_for_acceptance_before_following_request() {
        let (client, state, server) = initialized_fixture(axum::http::StatusCode::ACCEPTED).await;
        let retained_client = Arc::new(client);
        let client = retained_client.clone();
        let mut task = tokio::spawn(async move {
            let name = client.initialize("fixture-client").await?;
            client.list_tools().await?;
            Ok::<_, anyhow::Error>(name)
        });
        tokio::time::timeout(Duration::from_secs(2), state.entered.notified())
            .await
            .unwrap();
        let premature = tokio::time::timeout(Duration::from_millis(100), &mut task).await;
        let listed_before_acceptance = state.listed.load(std::sync::atomic::Ordering::SeqCst);
        state.release.notify_one();
        let stayed_pending = premature.is_err();
        let result = match premature {
            Ok(result) => result,
            Err(_) => tokio::time::timeout(Duration::from_secs(2), task)
                .await
                .unwrap(),
        };
        server.abort();
        let _ = server.await;
        assert!(
            stayed_pending,
            "initialize returned before initialized POST acceptance"
        );
        assert_eq!(
            listed_before_acceptance, 0,
            "tools/list preceded initialized acceptance"
        );
        assert_eq!(result.unwrap().unwrap(), "fixture");
    }

    #[tokio::test]
    async fn http_initialized_rejection_reaches_initialize_caller() {
        let (client, state, server) =
            initialized_fixture(axum::http::StatusCode::BAD_GATEWAY).await;
        let retained_client = Arc::new(client);
        let client = retained_client.clone();
        let task = tokio::spawn(async move { client.initialize("fixture-client").await });
        tokio::time::timeout(Duration::from_secs(2), state.entered.notified())
            .await
            .unwrap();
        state.release.notify_one();
        let result = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        server.abort();
        let _ = server.await;
        let error = result.expect_err("rejected initialized POST must fail initialize");
        let chain = format!("{error:#}");
        assert!(chain.contains("502 Bad Gateway"), "{chain}");
        assert!(chain.contains("not valid UTF-8"), "{chain}");
    }

    #[tokio::test]
    async fn http_initialized_wait_does_not_block_independent_requests() {
        let (client, state, server) = initialized_fixture(axum::http::StatusCode::ACCEPTED).await;
        let client = Arc::new(client);
        let initializing = client.clone();
        let task = tokio::spawn(async move { initializing.initialize("fixture-client").await });
        tokio::time::timeout(Duration::from_secs(2), state.entered.notified())
            .await
            .unwrap();
        // An already independent caller must still get responses while the
        // required notification waits; this is not the sequential startup flow.
        let result = tokio::time::timeout(Duration::from_millis(500), client.list_tools()).await;
        let pending = !task.is_finished();
        state.release.notify_one();
        let initialized = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        server.abort();
        let _ = server.await;
        assert!(result
            .expect("notification wait must not block I/O routing")
            .unwrap()
            .is_empty());
        assert!(pending);
        initialized.unwrap();
    }

    #[tokio::test]
    async fn http_initialized_acceptance_deadline_reaches_caller() {
        let (client, state, server) = initialized_fixture(axum::http::StatusCode::ACCEPTED).await;
        let client = client.with_timeout(Duration::from_millis(100));
        let task = tokio::spawn(async move { client.initialize("fixture-client").await });
        tokio::time::timeout(Duration::from_secs(2), state.entered.notified())
            .await
            .unwrap();
        let result = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        state.release.notify_one();
        server.abort();
        let _ = server.await;
        let error = result.unwrap_err();
        assert!(
            format!("{error:#}").contains("MCP HTTP POST timed out"),
            "{error:#}"
        );
    }

    async fn read_fixture_request(
        socket: tokio::net::TcpStream,
    ) -> BufReader<tokio::net::TcpStream> {
        let mut socket = BufReader::new(socket);
        let mut length = 0;
        loop {
            let mut line = String::new();
            assert!(socket.read_line(&mut line).await.unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse::<usize>().unwrap();
            }
        }
        assert!(length < 4096);
        socket.read_exact(&mut vec![0; length]).await.unwrap();
        socket
    }

    #[tokio::test]
    async fn http_initialized_last_client_drop_cancels_post() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (started_tx, started_rx) = oneshot::channel();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = read_fixture_request(socket).await;
            let body = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","serverInfo":{"name":"fixture"}}}"#;
            socket.get_mut().write_all(format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()
            ).as_bytes()).await.unwrap();
            socket.get_mut().shutdown().await.unwrap();
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = read_fixture_request(socket).await;
            started_tx.send(()).unwrap();
            assert_eq!(
                socket.read(&mut [0; 1]).await.unwrap(),
                0,
                "last client drop must abort initialized POST"
            );
        });
        let mut transport = HttpTransport::connect(&format!("http://{addr}/mcp"))
            .await
            .unwrap();
        transport.poster.client = reqwest::Client::builder().no_proxy().build().unwrap();
        let client = crate::client::McpClient::new(Box::new(transport))
            .with_timeout(Duration::from_secs(60));
        let task = tokio::spawn(async move { client.initialize("fixture-client").await });
        tokio::time::timeout(Duration::from_secs(2), started_rx)
            .await
            .unwrap()
            .unwrap();
        task.abort();
        let _ = task.await;
        tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn http_completion_ack_is_released_on_transport_close_and_drop() {
        for close in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (started_tx, started_rx) = oneshot::channel();
            let server = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = read_fixture_request(socket).await;
                started_tx.send(()).unwrap();
                assert_eq!(socket.read(&mut [0; 1]).await.unwrap(), 0);
            });
            let mut transport = HttpTransport::connect(&format!("http://{addr}/mcp"))
                .await
                .unwrap();
            transport.poster.client = reqwest::Client::builder().no_proxy().build().unwrap();
            let (ack, result) = oneshot::channel();
            transport
                .send_with_ack(
                    r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                    Duration::from_secs(60),
                    ack,
                )
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(2), started_rx)
                .await
                .unwrap()
                .unwrap();
            if close {
                transport.close().await.unwrap();
            }
            drop(transport);
            assert!(tokio::time::timeout(Duration::from_secs(2), result)
                .await
                .unwrap()
                .is_err());
            tokio::time::timeout(Duration::from_secs(2), server)
                .await
                .unwrap()
                .unwrap();
        }
    }

    #[tokio::test]
    async fn default_completion_ack_preserves_returned_send_error() {
        struct FailedSend;
        #[async_trait]
        impl Transport for FailedSend {
            async fn send(&mut self, _: &str) -> Result<()> {
                bail!("fixture send failure")
            }
            async fn recv(&mut self) -> Result<Option<String>> {
                std::future::pending().await
            }
            async fn close(&mut self) -> Result<()> {
                Ok(())
            }
        }
        let (ack, result) = oneshot::channel();
        let error = FailedSend
            .send_with_ack("{}", Duration::from_secs(1), ack)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("fixture send failure"));
        assert!(result
            .await
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("fixture send failure"));
    }

    enum ReplyFraming {
        Length(u64),
        Chunked,
        UntilEof,
    }

    /// Serve one bounded synthetic reply. A held-open reply proves rejection
    /// without EOF; the caller always aborts and joins this fixture afterward.
    async fn send_fixture_reply(
        status: &str,
        content_type: &str,
        framing: ReplyFraming,
        body: Vec<u8>,
        hold_open: bool,
    ) -> (Result<bool>, HttpTransport) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let framing_header = match framing {
            ReplyFraming::Length(len) => format!("Content-Length: {len}\r\n"),
            ReplyFraming::Chunked => "Transfer-Encoding: chunked\r\n".to_string(),
            ReplyFraming::UntilEof => String::new(),
        };
        let headers = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\n{framing_header}Connection: close\r\n\r\n"
        );
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            if socket.read(&mut request).await.is_err()
                || socket.write_all(headers.as_bytes()).await.is_err()
            {
                return;
            }
            for chunk in body.chunks(16 * 1024) {
                if matches!(framing, ReplyFraming::Chunked)
                    && socket
                        .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
                        .await
                        .is_err()
                {
                    return;
                }
                if socket.write_all(chunk).await.is_err() {
                    return;
                }
                if matches!(framing, ReplyFraming::Chunked)
                    && socket.write_all(b"\r\n").await.is_err()
                {
                    return;
                }
            }
            if hold_open {
                std::future::pending::<()>().await;
            } else if matches!(framing, ReplyFraming::Chunked) {
                let _ = socket.write_all(b"0\r\n\r\n").await;
            }
        });
        let mut transport = HttpTransport::connect(&format!("http://{addr}/mcp"))
            .await
            .unwrap();
        transport.poster.client = reqwest::Client::builder().no_proxy().build().unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(30),
            transport
                .poster
                .post_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#),
        )
        .await;
        server.abort();
        let _ = server.await;
        (result.expect("bounded HTTP fixture must finish"), transport)
    }

    #[tokio::test]
    async fn http_transport_rejects_chunked_reply_without_content_length() {
        let (result, mut transport) = send_fixture_reply(
            "200 OK",
            "application/json",
            ReplyFraming::Chunked,
            vec![b'x'; MAX_MESSAGE_BYTES as usize + 1],
            true,
        )
        .await;
        let err = result.unwrap_err();
        assert!(format!("{err:#}").contains("exceeds"), "{err:#}");
        assert!(
            transport.inbound_rx.try_recv().is_err(),
            "no partial reply queued"
        );
    }

    #[tokio::test]
    async fn http_transport_rejects_close_delimited_reply_without_content_length() {
        let (result, _) = send_fixture_reply(
            "200 OK",
            "application/json",
            ReplyFraming::UntilEof,
            vec![b'x'; MAX_MESSAGE_BYTES as usize + 1],
            true,
        )
        .await;
        let err = result.unwrap_err();
        assert!(format!("{err:#}").contains("exceeds"), "{err:#}");
    }

    #[tokio::test]
    async fn http_transport_accepts_exact_limit_chunked_json_reply() {
        let mut body = vec![b'x'; MAX_MESSAGE_BYTES as usize];
        body[0] = b'"';
        *body.last_mut().unwrap() = b'"';
        let (result, mut transport) = send_fixture_reply(
            "200 OK",
            "application/json",
            ReplyFraming::Chunked,
            body.clone(),
            false,
        )
        .await;
        result.unwrap();
        let received = transport
            .inbound_rx
            .try_recv()
            .expect("complete reply queued");
        assert_eq!(received.as_bytes(), body);
        assert!(transport.inbound_rx.try_recv().is_err(), "one reply only");
    }

    #[tokio::test]
    async fn http_transport_rejects_sse_overflow_before_event_terminator() {
        // Complete data lines without a blank line never dispatch an event.
        // Exercise the cumulative pre-parser cap independently of the parser's
        // handling of a single very long, unterminated line.
        let line = format!("data: {}\n", "x".repeat(1017));
        let mut body = line
            .repeat(MAX_MESSAGE_BYTES as usize / line.len() + 1)
            .into_bytes();
        body.truncate(MAX_MESSAGE_BYTES as usize + 1);
        let (result, mut transport) = send_fixture_reply(
            "200 OK",
            "text/event-stream",
            ReplyFraming::Chunked,
            body,
            true,
        )
        .await;
        let err = result.unwrap_err();
        assert!(format!("{err:#}").contains("exceeds"), "{err:#}");
        assert!(
            transport.inbound_rx.try_recv().is_err(),
            "no partial event queued"
        );
    }

    /// One unfinished `data:` line whose payload is `payload_len` bytes. The
    /// line has no end, so the event never terminates.
    fn unfinished_sse_line(payload_len: usize) -> Vec<u8> {
        let mut body = Vec::with_capacity(payload_len + 6);
        body.extend_from_slice(b"data: ");
        body.resize(payload_len + 6, b'x');
        body
    }

    #[tokio::test]
    async fn http_transport_rejects_one_unfinished_long_sse_line() {
        // The cap must reject a single over-long line while the server is still
        // sending it. The reply is 16 MiB + 6 bytes: the chunk that crosses the
        // cap arrives long before EOF, which the server withholds.
        let (result, mut transport) = send_fixture_reply(
            "200 OK",
            "text/event-stream",
            ReplyFraming::Chunked,
            unfinished_sse_line(MAX_MESSAGE_BYTES as usize),
            true,
        )
        .await;
        let err = result.unwrap_err();
        assert!(format!("{err:#}").contains("exceeds"), "{err:#}");
        assert!(
            transport.inbound_rx.try_recv().is_err(),
            "no partial event queued"
        );
    }

    #[tokio::test]
    async fn http_transport_accepts_long_sse_line_at_cap_limit() {
        // Boundary of the same path: a finished line exactly at the cap is not
        // rejected, and still parses into its event. A line alone dispatches
        // nothing; the blank line that terminates the event is the one byte the
        // cap has left.
        let payload_len = MAX_MESSAGE_BYTES as usize - "data: \n\n".len();
        let mut body = unfinished_sse_line(payload_len);
        body.extend_from_slice(b"\n\n");
        let (result, mut transport) = send_fixture_reply(
            "200 OK",
            "text/event-stream",
            ReplyFraming::Chunked,
            body,
            false,
        )
        .await;
        result.unwrap();
        let queued = transport
            .inbound_rx
            .try_recv()
            .expect("complete long line dispatched as one event");
        assert_eq!(queued.len(), payload_len);
        assert!(queued.bytes().all(|b| b == b'x'));
        assert!(transport.inbound_rx.try_recv().is_err(), "one event only");
    }

    #[tokio::test]
    async fn http_transport_error_body_failures_preserve_http_status() {
        for (framing, body, expected) in [
            (
                ReplyFraming::Length(MAX_MESSAGE_BYTES + 1),
                vec![],
                "exceeds",
            ),
            (ReplyFraming::Length(1), vec![0xff], "not valid UTF-8"),
            (
                ReplyFraming::Length(2),
                vec![b'x'],
                "reading MCP HTTP response body",
            ),
        ] {
            let (result, _) =
                send_fixture_reply("502 Bad Gateway", "text/plain", framing, body, false).await;
            let err = result.unwrap_err();
            assert!(err.to_string().contains("502 Bad Gateway"), "{err:#}");
            assert!(format!("{err:#}").contains(expected), "{err:#}");
        }
    }

    /// Exercise the actual client I/O task: a silent POST must neither prevent
    /// another POST nor stop responses from being routed to their waiters.
    #[tokio::test]
    async fn http_silent_post_does_not_block_other_client_requests() {
        use crate::client::McpClient;
        use axum::{extract::State, routing::post, Json, Router};
        use serde_json::{json, Value};
        use tokio::sync::Notify;

        async fn handle(State(started): State<Arc<Notify>>, Json(req): Json<Value>) -> Json<Value> {
            if req["method"] == "tools/call" {
                started.notify_one();
                std::future::pending::<()>().await;
            }
            Json(json!({"jsonrpc": "2.0", "id": req["id"], "result": {"tools": []}}))
        }

        let started = Arc::new(Notify::new());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/mcp", post(handle))
            .with_state(started.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let transport = HttpTransport::connect(&format!("http://{addr}/mcp"))
            .await
            .unwrap();
        let client =
            Arc::new(McpClient::new(Box::new(transport)).with_timeout(Duration::from_millis(500)));
        let slow_client = client.clone();
        let slow = tokio::spawn(async move {
            let limit = Duration::from_millis(500);
            slow_client.call_tool("silent", json!({}), limit).await
        });
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .unwrap();
        let tools = tokio::time::timeout(Duration::from_millis(250), client.list_tools())
            .await
            .expect("a silent POST must not block a later request")
            .unwrap();
        assert!(tools.is_empty());
        let error = slow.await.unwrap().unwrap_err();
        assert!(error.to_string().contains("timed out"), "{error:#}");
        assert!(client.list_tools().await.unwrap().is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn http_routes_sse_response_before_stream_closes() {
        use crate::client::McpClient;
        use axum::{
            body::{Body, Bytes},
            routing::post,
            Json, Router,
        };
        use serde_json::{json, Value};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/mcp",
            post(|Json(req): Json<Value>| async move {
                let data = format!(
                    "data: {}\n\n",
                    json!({
                        "jsonrpc": "2.0", "id": req["id"], "result": {"tools": []}
                    })
                );
                let stream = futures_util::stream::once(async move {
                    Ok::<_, std::io::Error>(Bytes::from(data))
                })
                .chain(futures_util::stream::pending());
                (
                    [("content-type", "text/event-stream")],
                    Body::from_stream(stream),
                )
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let transport = HttpTransport::connect(&format!("http://{addr}/mcp"))
            .await
            .unwrap();
        let client = McpClient::new(Box::new(transport)).with_timeout(Duration::from_secs(2));
        for _ in 0..2 {
            assert!(
                tokio::time::timeout(Duration::from_secs(1), client.list_tools())
                    .await
                    .expect("SSE response must not wait for EOF")
                    .unwrap()
                    .is_empty()
            );
        }
        drop(client);
        server.abort();
    }

    #[tokio::test]
    async fn http_post_timeout_fails_its_caller_and_cancels_request() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            assert!(socket.read(&mut request).await.unwrap() > 0);
            // Hold the response open; the POST deadline must close the socket.
            assert_eq!(socket.read(&mut request).await.unwrap(), 0);
        });
        let mut transport = HttpTransport::connect(&format!("http://{addr}/mcp"))
            .await
            .unwrap();
        let (ack, result) = oneshot::channel();
        transport
            .send_with_ack(
                r#"{"jsonrpc":"2.0","id":42,"method":"tools/list"}"#,
                Duration::from_millis(100),
                ack,
            )
            .await
            .unwrap();
        let error = tokio::time::timeout(Duration::from_secs(2), result)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(error.to_string().contains("timed out"), "{error:#}");
        tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn http_close_and_drop_cancel_outstanding_posts() {
        for close in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 4096];
                assert!(socket.read(&mut request).await.unwrap() > 0);
                started_tx.send(()).unwrap();
                assert_eq!(socket.read(&mut request).await.unwrap(), 0);
            });
            let mut transport = HttpTransport::connect(&format!("http://{addr}/mcp"))
                .await
                .unwrap();
            transport
                .send(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(2), started_rx)
                .await
                .unwrap()
                .unwrap();
            if close {
                transport.close().await.unwrap();
            }
            drop(transport);
            tokio::time::timeout(Duration::from_secs(2), server)
                .await
                .unwrap()
                .unwrap();
        }
    }

    #[test]
    fn try_take_line_extracts_and_keeps_remainder() {
        let mut buf = b"line1\nline2\n".to_vec();
        assert_eq!(try_take_line(&mut buf).unwrap().unwrap(), "line1");
        assert_eq!(buf, b"line2\n", "remainder kept for the next line");
        assert_eq!(try_take_line(&mut buf).unwrap().unwrap(), "line2");
        assert!(buf.is_empty());
        // No newline yet -> None, buffer untouched (caller reads more).
        let mut partial = b"half".to_vec();
        assert!(try_take_line(&mut partial).is_none());
        assert_eq!(partial, b"half");
        // CRLF trimmed.
        let mut crlf = b"x\r\n".to_vec();
        assert_eq!(try_take_line(&mut crlf).unwrap().unwrap(), "x");
    }

    #[test]
    fn try_take_line_resumes_after_a_partial_read() {
        // Models the cancellation-recovery contract: a recv() that was dropped
        // mid-line leaves its consumed bytes in `pending`; the next read appends
        // the rest, and the full frame comes back intact (not torn).
        let mut pending = Vec::new();
        pending.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"resu"); // partial
        assert!(try_take_line(&mut pending).is_none(), "no newline yet");
        pending.extend_from_slice(b"lt\":{}}\n"); // the rest arrives
        assert_eq!(
            try_take_line(&mut pending).unwrap().unwrap(),
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}",
            "frame reassembled intact across the split"
        );
    }

    #[test]
    fn first_line_end_finds_each_line_end_shape() {
        // No bytes and no terminator are both "no complete line yet".
        assert_eq!(first_line_end(b""), None);
        assert_eq!(first_line_end(b"abc"), None);
        // LF, CRLF and a lone CR each end the first line just past their bytes.
        assert_eq!(first_line_end(b"ab\ncd"), Some(3));
        assert_eq!(first_line_end(b"ab\r\ncd"), Some(4));
        assert_eq!(first_line_end(b"ab\rcd"), Some(3));
        // A line end at the very start.
        assert_eq!(first_line_end(b"\n"), Some(1));
        assert_eq!(first_line_end(b"\r\n"), Some(2));
        // The first end wins; later ends belong to the next line.
        assert_eq!(first_line_end(b"a\n\r\n"), Some(2));
    }

    #[test]
    fn first_line_end_holds_a_trailing_cr_for_its_possible_lf() {
        // A CR in the last byte of a chunk is not a line end yet: the LF that
        // would turn it into a CRLF may be the first byte of the next chunk.
        assert_eq!(first_line_end(b"ab\r"), None);
        // Once that LF arrives, the same line ends just past the CRLF.
        assert_eq!(first_line_end(b"ab\r\n"), Some(4));
    }

    #[test]
    fn split_complete_holds_an_unfinished_line_until_its_end_arrives() {
        let mut lines = CompleteLines::<()>::new(());
        let mut ready = Vec::new();
        assert!(!lines.split_complete(b"da", &mut ready));
        assert!(ready.is_empty());
        assert_eq!(lines.partial, b"da");
        assert!(lines.split_complete(b"ta\n", &mut ready));
        assert_eq!(ready, b"data\n");
        assert!(lines.partial.is_empty());
    }

    #[test]
    fn split_complete_counts_a_crlf_split_across_chunks_once() {
        let mut lines = CompleteLines::<()>::new(());
        let mut ready = Vec::new();
        assert!(!lines.split_complete(b"a\r", &mut ready));
        assert!(ready.is_empty());
        assert!(lines.pending_cr);
        assert!(lines.split_complete(b"\nb", &mut ready));
        assert_eq!(ready, b"a\r\n");
        assert_eq!(lines.partial, b"b");
        assert!(!lines.pending_cr);
    }

    #[test]
    fn split_complete_treats_a_lone_cr_at_a_chunk_boundary_as_a_line_end() {
        let mut lines = CompleteLines::<()>::new(());
        let mut ready = Vec::new();
        assert!(!lines.split_complete(b"a\r", &mut ready));
        assert!(lines.split_complete(b"b\n", &mut ready));
        assert_eq!(ready, b"a\rb\n");
        assert!(lines.partial.is_empty());
        assert!(!lines.pending_cr);
    }

    #[test]
    fn split_complete_releases_every_line_in_a_chunk_and_keeps_the_tail() {
        let mut lines = CompleteLines::<()>::new(());
        let mut ready = Vec::new();
        assert!(lines.split_complete(b"one\ntwo\r\nthree\rtail", &mut ready));
        assert_eq!(ready, b"one\ntwo\r\nthree\r");
        assert_eq!(lines.partial, b"tail");
    }

    #[test]
    fn check_response_size_accepts_the_cap_and_rejects_one_byte_more() {
        assert!(check_response_size(MAX_MESSAGE_BYTES).is_ok());
        assert!(check_response_size(MAX_MESSAGE_BYTES + 1).is_err());
    }

    #[tokio::test]
    async fn complete_lines_forwards_each_line_once_its_end_arrives() {
        use futures_util::stream;
        for (chunks, expected) in [
            // One line split across every chunk boundary.
            (
                vec!["data: {\"a\"", ":1}\n", "\ndata: 2\n\n"],
                vec!["data: {\"a\":1}\n", "\ndata: 2\n\n"],
            ),
            // CRLF split across chunks: the lone trailing CR is held back
            // until the LF arrives, so it never becomes a line end of its own.
            // Each item is what one chunk settles, so the held line and the
            // CR LF that ends it travel together.
            (
                vec!["data: 1\r", "\n\r", "\ndata: 2\r\n"],
                vec!["data: 1\r\n", "\r\ndata: 2\r\n"],
            ),
            // CR-delimited lines: a CR followed by a non-LF byte ends its line
            // at the CR. One chunk settles all three lines, so one item.
            (
                vec!["data: 1\rdata: 2\r", "\ndata: 3\r\r"],
                vec!["data: 1\rdata: 2\r\ndata: 3\r\r"],
            ),
            // A CR-delimited event split across chunks: the trailing CR is
            // held, and the next chunk's lone CR ends the blank line. The
            // complete event is delivered while the stream is still open.
            (vec!["data: 1\r", "\r"], vec!["data: 1\r\r"]),
            // The held CR resolved as a line end of its own by the next line.
            (
                vec!["data: 1\r", "data: 2\r"],
                vec!["data: 1\r", "data: 2\r"],
            ),
            // EOF with an unfinished line: the stream simply ends.
            (vec!["data: 1\ndata"], vec!["data: 1\n"]),
            // EOF settles a held CR: the line it ends was complete.
            (vec!["data: 1\r"], vec!["data: 1\r"]),
        ] {
            let lines: Vec<String> = CompleteLines::new(stream::iter(
                chunks
                    .into_iter()
                    .map(|chunk| Ok::<&[u8], ()>(chunk.as_bytes())),
            ))
            .map(|line| String::from_utf8(line.unwrap()).unwrap())
            .collect()
            .await;
            assert_eq!(lines, expected);
        }
    }

    #[tokio::test]
    async fn complete_lines_delivers_cr_delimited_event_before_stream_closes() {
        use futures_util::stream;
        // The regression: a CR ending the `data:` line in one chunk and the
        // CR ending the blank line in the next. Neither chunk holds a line end
        // on its own, so the complete event used to stay withheld until EOF.
        let chunks = ["data: 1\r", "\r"];
        let events = CompleteLines::new(stream::iter(
            chunks
                .into_iter()
                .map(|chunk| Ok::<&[u8], ()>(chunk.as_bytes())),
        ))
        .chain(stream::pending())
        .eventsource();
        tokio::pin!(events);
        let event = tokio::time::timeout(Duration::from_secs(1), events.next())
            .await
            .expect("a complete event must not wait for later chunks or EOF")
            .expect("the stream stays open")
            .unwrap();
        assert_eq!(event.data, "1");
    }

    #[tokio::test]
    async fn complete_lines_holds_an_unfinished_line_across_many_chunks() {
        use futures_util::stream;
        // ~16 MiB in 16 KiB chunks with no line end: linear work, so this
        // must finish well inside the deadline. Before the framing adapter the
        // same bytes were rescanned from the start of the line on every chunk.
        let chunk = [b'x'; 16 * 1024];
        let chunks = std::iter::repeat_n(Ok::<&[u8], ()>(&chunk[..]), 1024);
        let lines = tokio::time::timeout(
            Duration::from_secs(5),
            CompleteLines::new(stream::iter(chunks)).collect::<Vec<_>>(),
        )
        .await
        .expect("an unfinished line must not be rescanned per chunk");
        assert!(lines.is_empty(), "no complete line before EOF");
    }

    #[tokio::test]
    async fn complete_lines_delivers_events_as_their_lines_complete() {
        use futures_util::stream;
        // An event is dispatched as soon as its blank line arrives; the
        // following unfinished event is not awaited.
        let chunks = ["data: 1\n", "\ndata: 2\n\ndata: 3", "\n\n"];
        let events = CompleteLines::new(stream::iter(
            chunks
                .into_iter()
                .map(|chunk| Ok::<&[u8], ()>(chunk.as_bytes())),
        ))
        .eventsource();
        tokio::pin!(events);
        async fn next<S>(events: &mut S) -> String
        where
            S: Stream<
                    Item = Result<
                        eventsource_stream::Event,
                        eventsource_stream::EventStreamError<()>,
                    >,
                > + Unpin,
        {
            tokio::time::timeout(Duration::from_secs(1), events.next())
                .await
                .expect("a complete event must not wait for later chunks")
                .expect("the stream stays open")
                .unwrap()
                .data
        }
        assert_eq!(next(&mut events).await, "1");
        assert_eq!(next(&mut events).await, "2");
        assert_eq!(next(&mut events).await, "3");
        assert!(events.next().await.is_none());
    }

    #[tokio::test]
    async fn http_connect_rejects_empty_endpoint() {
        let err = HttpTransport::connect("   ").await.unwrap_err();
        assert!(err.to_string().contains("no endpoint URL"));
    }

    #[tokio::test]
    async fn http_connect_rejects_non_http_endpoint() {
        // A `command`-style value (e.g. `npx`) wrongly placed in an http server
        // entry is a config mistake we name loudly rather than POST to.
        let err = HttpTransport::connect("npx").await.unwrap_err();
        assert!(
            err.to_string().contains("http:// or https://"),
            "got: {err}"
        );
        match err {
            McpTransportError::HttpConnectionFailed { endpoint, .. } => {
                assert_eq!(endpoint, "npx");
            }
        }
    }

    /// Serve one response, deliberately splitting streamed bodies across reads.
    async fn response_transport(headers: String, body: Vec<u8>) -> HttpTransport {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 4096];
            let _ = socket.read(&mut request).await;
            let chunked = headers.contains("Transfer-Encoding: chunked");
            if socket.write_all(headers.as_bytes()).await.is_err() {
                return;
            }
            for chunk in body.chunks(64 * 1024) {
                if chunked
                    && socket
                        .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
                        .await
                        .is_err()
                {
                    return;
                }
                if socket.write_all(chunk).await.is_err() {
                    return;
                }
                if chunked && socket.write_all(b"\r\n").await.is_err() {
                    return;
                }
            }
            if chunked {
                let _ = socket.write_all(b"0\r\n\r\n").await;
            }
        });
        HttpTransport::connect(&format!("http://{addr}/mcp"))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn http_rejects_oversized_content_length_without_reading_body() {
        for status in ["200 OK", "202 Accepted", "500 Internal Server Error"] {
            for content_type in ["application/json", "text/event-stream"] {
                let mut transport = response_transport(
                    format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        MAX_MESSAGE_BYTES + 1
                    ),
                    Vec::new(),
                ).await;
                let err = transport.poster.post_line("{}").await.unwrap_err();
                assert!(format!("{err:#}").contains("exceeds"), "{err:#}");
                assert!(transport.inbound_rx.try_recv().is_err());
            }
        }
    }

    #[tokio::test]
    async fn http_bounds_chunked_and_unknown_length_json_and_errors() {
        for status in ["200 OK", "500 Internal Server Error"] {
            for framing in ["", "Transfer-Encoding: chunked\r\n"] {
                let mut transport = response_transport(
                    format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{framing}Connection: close\r\n\r\n"),
                    vec![b'x'; MAX_MESSAGE_BYTES as usize + 1],
                ).await;
                let err = transport.poster.post_line("{}").await.unwrap_err();
                assert!(format!("{err:#}").contains("exceeds"), "{err:#}");
                assert!(transport.inbound_rx.try_recv().is_err());
            }
        }
    }

    #[tokio::test]
    async fn http_accepts_json_at_limit_and_preserves_small_error_body() {
        let mut body = vec![b'x'; MAX_MESSAGE_BYTES as usize];
        body[0] = b'"';
        *body.last_mut().unwrap() = b'"';
        let mut transport = response_transport(
            format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()),
            body.clone(),
        ).await;
        transport.poster.post_line("{}").await.unwrap();
        assert_eq!(transport.recv().await.unwrap().unwrap().as_bytes(), body);

        let transport = response_transport(
            "HTTP/1.1 500 Internal Server Error\r\nConnection: close\r\n\r\n".into(),
            b"diagnostic".to_vec(),
        )
        .await;
        let err = transport.poster.post_line("{}").await.unwrap_err();
        assert!(
            err.to_string()
                .contains("500 Internal Server Error: diagnostic"),
            "{err:#}"
        );
    }

    #[tokio::test]
    async fn http_bounds_sse_before_parser_buffers_oversized_events_or_comments() {
        for prefix in ["data: ", ": "] {
            // Many data lines without a blank line form one unfinished event.
            // Comments never yield events, but must still count toward the cap.
            let line = format!("{prefix}{}\n", "x".repeat(1024));
            let mut body = line
                .repeat(MAX_MESSAGE_BYTES as usize / line.len() + 1)
                .into_bytes();
            body.truncate(MAX_MESSAGE_BYTES as usize + 1);
            let mut transport = response_transport(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".into(),
                body,
            ).await;
            let err = transport.poster.post_line("{}").await.unwrap_err();
            assert!(format!("{err:#}").contains("exceeds"), "{err:#}");
            assert!(transport.inbound_rx.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn http_preserves_multiple_sse_events_and_multiline_data() {
        let mut transport = response_transport(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".into(),
            b"data: {\n data ignored\ndata: \"id\":1}\n\ndata: {\"id\":2}\n\n".to_vec(),
        ).await;
        transport.poster.post_line("{}").await.unwrap();
        assert_eq!(transport.recv().await.unwrap().unwrap(), "{\n\"id\":1}");
        assert_eq!(transport.recv().await.unwrap().unwrap(), "{\"id\":2}");
        assert!(transport.inbound_rx.try_recv().is_err());
    }

    /// A minimal one-request-per-connection HTTP MCP server for tests. It reads
    /// one POSTed JSON-RPC line, dispatches on the method, and replies with a
    /// single `application/json` JSON-RPC body. Enough to exercise the transport
    /// end-to-end without pulling a web framework into this crate.
    async fn spawn_mock_http_mcp() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    // Read headers + body. Bodies here are tiny and sent in one
                    // shot, so a single read of the request is sufficient.
                    let mut buf = vec![0u8; 8192];
                    let n = match tokio::io::AsyncReadExt::read(&mut sock, &mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
                    let parsed: serde_json::Value =
                        serde_json::from_str(body.trim()).unwrap_or(serde_json::Value::Null);
                    let method = parsed.get("method").and_then(|m| m.as_str()).unwrap_or("");
                    let id = parsed.get("id").cloned();

                    // Notifications (no id) → 202 with no body, per spec.
                    // `Connection: close`: this mock serves one request per accepted
                    // socket, so it must opt out of keep-alive — otherwise reqwest
                    // pools the server-closed connection and reuses it for the next
                    // request, racing the FIN under parallel test load.
                    if id.is_none() {
                        let _ = sock
                            .write_all(
                                b"HTTP/1.1 202 Accepted\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                            )
                            .await;
                        return;
                    }

                    let result = match method {
                        "initialize" => serde_json::json!({
                            "protocolVersion": "2025-06-18",
                            "capabilities": { "tools": { "listChanged": true } },
                            "serverInfo": { "name": "mock-http", "version": "0.0.0" }
                        }),
                        "tools/list" => serde_json::json!({
                            "tools": [{
                                "name": "echo",
                                "description": "echoes input",
                                "inputSchema": { "type": "object" }
                            }]
                        }),
                        _ => serde_json::json!({}),
                    };
                    let payload = serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": result
                    })
                    .to_string();

                    // Assign a session id on the initialize response, as a real
                    // streamable-HTTP server may.
                    let session_hdr = if method == "initialize" {
                        "Mcp-Session-Id: test-session-123\r\n"
                    } else {
                        ""
                    };
                    // `Connection: close` — one request per socket, so opt out of
                    // keep-alive to avoid the client reusing a server-closed
                    // connection (see the 202 branch above).
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n{session_hdr}Content-Length: {}\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}/mcp")
    }

    #[tokio::test]
    async fn http_transport_sends_and_receives_json_response() {
        let endpoint = spawn_mock_http_mcp().await;
        let mut t = HttpTransport::connect(&endpoint).await.unwrap();

        // initialize round-trip.
        t.send(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
            .await
            .unwrap();
        let line = t.recv().await.unwrap().expect("a response line");
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["id"], 1);
        assert_eq!(v["result"]["serverInfo"]["name"], "mock-http");

        // The session id from the initialize response is captured for reuse.
        assert_eq!(t.poster.session().id, Some("test-session-123".to_string()));

        // A notification draws no queued reply (202, no body).
        t.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .await
            .unwrap();

        // tools/list round-trip yields the advertised tool.
        t.send(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#)
            .await
            .unwrap();
        let line = t.recv().await.unwrap().expect("a tools/list response");
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["result"]["tools"][0]["name"], "echo");
    }
}
