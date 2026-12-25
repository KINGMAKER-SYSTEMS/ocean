//! Minimal localhost HTTP/1.1 callback server.
//!
//! Mirrors OMP's `registry/oauth/callback-server.ts`: bind `127.0.0.1` first,
//! parse only the GET request line, route between the callback path, a `/launch`
//! 302 shortcut, and a 404 for everything else (browser favicons must not
//! consume the flow). Keeps serving until the callback resolves or the
//! [`super::FLOW_TIMEOUT_SECS`] grace period elapses (enforced by the caller).
//! The browser always receives its response before the flow is resolved.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use parking_lot::Mutex;
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;

const LAUNCH_PATH: &str = "/launch";
// Bound the entire connection, including trickled request lines and stalled writes.
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);

/// Outcome of a single callback hit.
#[derive(Debug)]
pub enum CallbackResult {
    /// A valid authorization code + echoed state.
    Ok {
        code: String,
        state: String,
        client_id: Option<String>,
        /// Who says it sent the browser here (RFC 9207), if it says so.
        iss: Option<String>,
    },
    /// A terminal error detected at the callback after valid state (provider
    /// `error` or missing code).
    Err(String),
}

/// How and where to bind the callback server.
pub struct BindSpec {
    pub callback_path: String,
    pub preferred_port: u16,
    pub allow_fallback: bool,
    /// When set, this exact URI is advertised to the provider and no port
    /// fallback is permitted (Codex only allows its registered URI).
    pub fixed_redirect_uri: Option<String>,
    /// Host to advertise for dynamically allocated ports.
    pub redirect_host: String,
    pub label: String,
}

struct ServerShared {
    callback_path: String,
    expected_state: String,
    /// Pending authorize URL served by `/launch`; `None` ⇒ 503.
    pending: Mutex<Option<String>>,
    /// One-shot resolver, taken on the first callback resolution.
    tx: Mutex<Option<oneshot::Sender<CallbackResult>>>,
}

/// Waits on a local port for the browser to come back from a sign-in page.
pub struct CallbackServer {
    pub redirect_uri: String,
    pub launch_url: String,
    shared: Arc<ServerShared>,
    rx: Option<oneshot::Receiver<CallbackResult>>,
    accept_task: Option<JoinHandle<()>>,
}

/// Takes a callback that could not reach the [`CallbackServer`], because the
/// browser runs on another machine.
#[derive(Clone)]
pub struct PastedCallback(Arc<ServerShared>);

impl PastedCallback {
    /// Resolve the login with the address the browser was sent to in the end.
    /// Anything that does not belong to this login changes nothing.
    pub fn accept(&self, address: &str) -> Result<()> {
        let address = address.trim();
        let address = address.split_once('#').map_or(address, |(page, _)| page);
        let (_, query) = address
            .split_once('?')
            .context("that is not the address the sign-in page sent the browser to")?;
        let (sender, result) = self
            .0
            .take(query)
            .map_err(|rejected| anyhow!(rejected.why))?;
        sender
            .send(result)
            .map_err(|_| anyhow!("this login has ended"))
    }
}

/// Why a callback does not count, and the HTTP status that says so.
struct Rejected {
    status: u16,
    why: &'static str,
}

impl ServerShared {
    /// What the callback with this query says, and where to tell it. A callback
    /// without the right state does not consume the one-shot sender: whoever
    /// guesses the callback address must not be able to cancel the real login.
    fn take(
        &self,
        query: &str,
    ) -> Result<(oneshot::Sender<CallbackResult>, CallbackResult), Rejected> {
        let get = |key| crate::util::query_get(query, key);
        let state = get("state").unwrap_or_default();
        if state != self.expected_state {
            return Err(Rejected {
                status: 500,
                why: "state mismatch - possible CSRF attack",
            });
        }
        let sender = self.tx.lock().take();
        let sender = sender.ok_or(Rejected {
            status: 409,
            why: "login already completed",
        })?;
        let result = if let Some(error) = get("error") {
            let detail = get("error_description").unwrap_or(error);
            CallbackResult::Err(format!("authorization failed: {detail}"))
        } else {
            match get("code") {
                None => CallbackResult::Err("missing authorization code".to_string()),
                Some(code) => CallbackResult::Ok {
                    code,
                    state,
                    client_id: get("client_id"),
                    iss: get("iss"),
                },
            }
        };
        Ok((sender, result))
    }
}

impl CallbackServer {
    pub async fn bind(spec: &BindSpec, expected_state: String) -> Result<Self> {
        let listener = bind_loopback(spec).await?;
        let port = listener.local_addr()?.port();
        let redirect_uri = spec.fixed_redirect_uri.clone().unwrap_or_else(|| {
            format!("http://{}:{port}{}", spec.redirect_host, spec.callback_path)
        });
        let launch_url = format!("http://localhost:{port}{LAUNCH_PATH}");

        let (tx, rx) = oneshot::channel();
        let shared = Arc::new(ServerShared {
            callback_path: spec.callback_path.clone(),
            expected_state,
            pending: Mutex::new(None),
            tx: Mutex::new(Some(tx)),
        });

        let accept_shared = shared.clone();
        let accept_task = tokio::spawn(async move {
            // Dropping this set when the accept task is aborted also aborts all
            // in-flight handlers, rather than detaching their tasks and sockets.
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => match accepted {
                        Ok((stream, _addr)) => {
                            let s = accept_shared.clone();
                            connections.spawn(async move {
                                // Expiry drops the handler future and its stream.
                                let _ = timeout(CONNECTION_TIMEOUT, handle_connection(stream, s)).await;
                            });
                        }
                        Err(err) => {
                            tracing::debug!(error = %err, "callback accept error; stopping loop");
                            break;
                        }
                    },
                    // Reap completed tasks throughout the login window.
                    _ = connections.join_next(), if !connections.is_empty() => {}
                }
            }
        });

        Ok(Self {
            redirect_uri,
            launch_url,
            shared,
            rx: Some(rx),
            accept_task: Some(accept_task),
        })
    }

    pub fn pasted(&self) -> PastedCallback {
        PastedCallback(self.shared.clone())
    }

    pub fn set_pending_url(&self, url: String) {
        *self.shared.pending.lock() = Some(url);
    }

    pub fn clear_pending(&self) {
        *self.shared.pending.lock() = None;
    }

    /// Await the one and only callback resolution.
    pub async fn next_result(&mut self) -> Result<CallbackResult> {
        let rx = self
            .rx
            .take()
            .context("callback receiver already consumed")?;
        match rx.await {
            Ok(result) => Ok(result),
            Err(_) => Err(anyhow!(
                "callback server stopped without resolving the login"
            )),
        }
    }
}

impl Drop for CallbackServer {
    fn drop(&mut self) {
        if let Some(task) = self.accept_task.take() {
            task.abort();
        }
    }
}

async fn bind_loopback(spec: &BindSpec) -> Result<TcpListener> {
    match TcpListener::bind(("127.0.0.1", spec.preferred_port)).await {
        Ok(listener) => Ok(listener),
        Err(err) => {
            if spec.allow_fallback {
                let listener = TcpListener::bind(("127.0.0.1", 0)).await.with_context(|| {
                    format!(
                        "callback port {} unavailable and ephemeral bind failed: {err}",
                        spec.preferred_port
                    )
                })?;
                let ephemeral = listener.local_addr()?.port();
                tracing::warn!(
                    label = %spec.label,
                    preferred = spec.preferred_port,
                    ephemeral,
                    "preferred callback port unavailable; using ephemeral port"
                );
                Ok(listener)
            } else {
                Err(anyhow!(
                    "port {} busy (another {} login running?) — free it and retry: {err}",
                    spec.preferred_port,
                    spec.label
                ))
            }
        }
    }
}

async fn handle_connection(mut stream: TcpStream, shared: Arc<ServerShared>) {
    // Minimal HTTP/1.1: the request line is all we need. Read until a newline
    // appears (it arrives first) or 8 KiB, then ignore the rest.
    let mut data = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    loop {
        match stream.read(&mut tmp).await {
            Ok(0) => break,
            Ok(n) => data.extend_from_slice(&tmp[..n]),
            Err(_) => return,
        }
        if data.contains(&b'\n') || data.len() > 8192 {
            break;
        }
    }

    let newline = data.iter().position(|&b| b == b'\n').unwrap_or(data.len());
    let request_line = std::str::from_utf8(&data[..newline])
        .unwrap_or("")
        .trim_end_matches('\r');
    let mut parts = request_line.split_whitespace();
    let _method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target, ""),
    };

    if path == shared.callback_path.as_str() {
        handle_callback(&mut stream, query, &shared).await;
    } else if path == LAUNCH_PATH {
        let pending = shared.pending.lock().clone();
        match pending {
            Some(url) => write_redirect(&mut stream, &url).await,
            None => {
                write_response(
                    &mut stream,
                    503,
                    "text/plain; charset=utf-8",
                    "OAuth launch URL is no longer active",
                )
                .await
            }
        }
    } else {
        write_response(&mut stream, 404, "text/plain; charset=utf-8", "Not Found").await;
    }
}

async fn handle_callback<W: AsyncWrite + Unpin>(
    stream: &mut W,
    query: &str,
    shared: &ServerShared,
) {
    let (sender, result) = match shared.take(query) {
        Ok(taken) => taken,
        Err(Rejected { status, why }) => {
            write_response(stream, status, "text/html; charset=utf-8", &error_html(why)).await;
            return;
        }
    };

    let (status, body) = match &result {
        CallbackResult::Ok { .. } => (200u16, success_html()),
        CallbackResult::Err(msg) => (500u16, error_html(msg)),
    };
    // Respond to the browser BEFORE resolving the flow / performing exchange.
    write_response(stream, status, "text/html; charset=utf-8", &body).await;

    let _ = sender.send(result);
}

async fn write_response<W: AsyncWrite + Unpin>(
    stream: &mut W,
    status: u16,
    content_type: &str,
    body: &str,
) {
    let reason = reason_phrase(status);
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.flush().await;
}

async fn write_redirect(stream: &mut TcpStream, location: &str) {
    let response = format!(
        "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.flush().await;
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        302 => "Found",
        404 => "Not Found",
        409 => "Conflict",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "OK",
    }
}

fn success_html() -> String {
    "<!doctype html>\n<html lang=\"en\">\n<head><meta charset=\"utf-8\"><title>Ocean — login</title></head>\n<body><h1>Ocean — login complete.</h1><p>You can close this tab.</p></body>\n</html>\n".to_string()
}

fn error_html(message: &str) -> String {
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head><meta charset=\"utf-8\"><title>Ocean — login</title></head>\n<body><h1>Ocean — login failed.</h1><p>{}</p></body>\n</html>\n",
        html_escape(message)
    )
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{
        error_html, handle_callback, html_escape, reason_phrase, success_html, BindSpec,
        CallbackResult, CallbackServer, ServerShared, CONNECTION_TIMEOUT,
    };
    use std::cell::Cell;
    use std::future::{poll_fn, Future};
    use std::pin::{pin, Pin};
    use std::sync::Arc;
    use std::task::{Context, Poll};
    use std::time::Duration;

    use parking_lot::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::sync::oneshot;
    use tokio::time::timeout;

    #[test]
    fn reason_phrase_maps_callback_statuses_and_defaults_to_ok() {
        for (status, expected) in [
            (200, "OK"),
            (302, "Found"),
            (404, "Not Found"),
            (409, "Conflict"),
            (500, "Internal Server Error"),
            (503, "Service Unavailable"),
            (999, "OK"),
        ] {
            assert_eq!(reason_phrase(status), expected, "status {status}");
        }
    }

    #[test]
    fn html_escape_preserves_text_except_for_five_special_characters() {
        assert_eq!(
            html_escape(r#"Café & <東京> "yes" 'no'"#),
            "Café &amp; &lt;東京&gt; &quot;yes&quot; &#39;no&#39;"
        );
    }

    #[test]
    fn error_html_escapes_provider_message() {
        let page = error_html("Denied: <script>alert(1)</script>");
        assert!(page.contains("Denied: &lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!page.contains("<script>"));
    }

    /// Explicitly polled by the test: stage 0 blocks writes, stage 1 blocks
    /// flush, and stage 2 allows the response to finish. No timers or scheduling
    /// assumptions are needed to observe publication while either is pending.
    struct ResponseBarrier<'a> {
        stage: &'a Cell<u8>,
        bytes: Vec<u8>,
    }

    impl AsyncWrite for ResponseBarrier<'_> {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            if self.stage.get() == 0 {
                return Poll::Pending;
            }
            self.bytes.extend_from_slice(buf);
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            if self.stage.get() < 2 {
                Poll::Pending
            } else {
                Poll::Ready(Ok(()))
            }
        }

        fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            self.poll_flush(cx)
        }
    }

    /// A Claude-shaped spec bound to an OS-assigned ephemeral port (preferred
    /// port 0), so parallel tests never collide on 54545.
    fn ephemeral_spec() -> BindSpec {
        BindSpec {
            callback_path: "/callback".into(),
            preferred_port: 0,
            allow_fallback: true,
            fixed_redirect_uri: None,
            redirect_host: "localhost".into(),
            label: "test".into(),
        }
    }

    /// Parse the bound port out of the advertised redirect_uri.
    fn port_of(server: &CallbackServer) -> u16 {
        let rest = server
            .redirect_uri
            .strip_prefix("http://localhost:")
            .expect("redirect_uri is localhost");
        rest.split('/')
            .next()
            .expect("port")
            .parse()
            .expect("numeric")
    }

    async fn get(port: u16, target: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect");
        let req = format!("GET {target} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).await.expect("write");
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.expect("read");
        String::from_utf8_lossy(&buf).into_owned()
    }

    fn status_and_body(resp: &str) -> (u16, &str) {
        let status = resp
            .split_whitespace()
            .nth(1)
            .expect("status token")
            .parse()
            .expect("numeric status");
        let body = resp.split("\r\n\r\n").nth(1).unwrap_or("");
        (status, body)
    }

    #[tokio::test]
    async fn idle_connection_times_out_without_consuming_flow() {
        let mut server = CallbackServer::bind(&ephemeral_spec(), "S".to_string())
            .await
            .expect("bind");
        let port = port_of(&server);
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect");
        let mut byte = [0];
        let n = timeout(
            CONNECTION_TIMEOUT + Duration::from_secs(2),
            stream.read(&mut byte),
        )
        .await
        .expect("idle connection should close by its deadline")
        .expect("read");
        assert_eq!(n, 0, "idle connection should close with EOF");

        assert_eq!(
            status_and_body(&get(port, "/callback?code=C&state=S").await).0,
            200
        );
        assert!(matches!(
            server.next_result().await.expect("result"),
            CallbackResult::Ok { .. }
        ));
    }

    #[tokio::test]
    async fn dropping_server_closes_in_flight_connection() {
        let server = CallbackServer::bind(&ephemeral_spec(), "S".to_string())
            .await
            .expect("bind");
        let mut stream = TcpStream::connect(("127.0.0.1", port_of(&server)))
            .await
            .expect("connect");
        // Wait until a handler owns the connection, not merely the listen backlog.
        timeout(Duration::from_secs(1), async {
            while Arc::strong_count(&server.shared) < 3 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("connection accepted");
        drop(server);

        let mut byte = [0];
        let n = timeout(Duration::from_secs(1), stream.read(&mut byte))
            .await
            .expect("drop should close handlers before their connection deadline")
            .expect("read");
        assert_eq!(n, 0, "dropping server should close accepted sockets");
    }

    #[tokio::test]
    async fn success_callback_resolves_and_serves_200_first() {
        let (tx, rx) = oneshot::channel();
        let shared = ServerShared {
            callback_path: "/callback".to_string(),
            expected_state: "STATE".to_string(),
            pending: Mutex::new(None),
            tx: Mutex::new(Some(tx)),
        };
        let stage = Cell::new(0);
        let mut writer = ResponseBarrier {
            stage: &stage,
            bytes: Vec::new(),
        };
        let mut result = pin!(rx);
        {
            let mut callback = pin!(handle_callback(
                &mut writer,
                "code=THECODE&state=STATE",
                &shared,
            ));
            for blocked_stage in 0..2 {
                stage.set(blocked_stage);
                assert!(poll_fn(|cx| Poll::Ready(callback.as_mut().poll(cx)))
                    .await
                    .is_pending());
                assert!(
                    poll_fn(|cx| Poll::Ready(result.as_mut().poll(cx)))
                        .await
                        .is_pending(),
                    "callback result published before response completed (stage {blocked_stage})"
                );
            }
            stage.set(2);
            callback.await;
        }
        let body = success_html();
        let expected = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        assert_eq!(writer.bytes, expected.as_bytes());
        match result.await.expect("winning result") {
            CallbackResult::Ok { code, state, .. } => {
                assert_eq!(code, "THECODE");
                assert_eq!(state, "STATE");
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn wrong_state_is_rejected_without_consuming_pending_flow() {
        let mut server = CallbackServer::bind(&ephemeral_spec(), "GOOD".to_string())
            .await
            .expect("bind");
        let port = port_of(&server);
        let resp = get(port, "/callback?code=x&state=BAD").await;
        let (status, body) = status_and_body(&resp);
        assert_eq!(status, 500);
        assert!(body.contains("state mismatch"), "body: {body}");

        let resp = get(port, "/callback?code=THECODE&state=GOOD").await;
        assert_eq!(status_and_body(&resp).0, 200);
        match server.next_result().await.expect("result") {
            CallbackResult::Ok { code, state, .. } => {
                assert_eq!(code, "THECODE");
                assert_eq!(state, "GOOD");
            }
            other => panic!("expected valid callback after wrong-state request, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn provider_error_is_authorization_failed() {
        let mut server = CallbackServer::bind(&ephemeral_spec(), "S".to_string())
            .await
            .expect("bind");
        let port = port_of(&server);
        let resp = get(
            port,
            "/callback?error=access_denied&error_description=user%20declined&state=S",
        )
        .await;
        let (status, body) = status_and_body(&resp);
        assert_eq!(status, 500);
        assert!(
            body.contains("authorization failed: user declined"),
            "body: {body}"
        );
        match server.next_result().await.expect("result") {
            CallbackResult::Err(msg) => assert!(msg.contains("authorization failed"), "msg: {msg}"),
            other => panic!("expected Err, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn wrong_state_with_provider_error_does_not_consume_pending_flow() {
        let mut server = CallbackServer::bind(&ephemeral_spec(), "GOOD".to_string())
            .await
            .expect("bind");
        let port = port_of(&server);
        let resp = get(port, "/callback?error=access_denied&state=BAD").await;
        let (status, body) = status_and_body(&resp);
        assert_eq!(status, 500);
        assert!(body.contains("state mismatch"), "body: {body}");

        let resp = get(port, "/callback?code=THECODE&state=GOOD").await;
        assert_eq!(status_and_body(&resp).0, 200);
        match server.next_result().await.expect("result") {
            CallbackResult::Ok { code, state, .. } => {
                assert_eq!(code, "THECODE");
                assert_eq!(state, "GOOD");
            }
            other => panic!("expected valid callback after wrong-state request, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn concurrent_valid_callbacks_only_acknowledge_the_winner() {
        let mut server = CallbackServer::bind(&ephemeral_spec(), "S".to_string())
            .await
            .expect("bind");
        let port = port_of(&server);
        let (first, second) = tokio::join!(
            get(port, "/callback?code=FIRST&state=S"),
            get(port, "/callback?code=SECOND&state=S"),
        );
        let first_status = status_and_body(&first).0;
        let second_status = status_and_body(&second).0;
        assert!(
            matches!((first_status, second_status), (200, 409) | (409, 200)),
            "statuses: {first_status}, {second_status}"
        );
        let loser = if first_status == 409 { &first } else { &second };
        assert!(status_and_body(loser).1.contains("Ocean — login failed."));
        let winning_code = if first_status == 200 {
            "FIRST"
        } else {
            "SECOND"
        };
        match server.next_result().await.expect("result") {
            CallbackResult::Ok { code, state, .. } => {
                assert_eq!(code, winning_code);
                assert_eq!(state, "S");
            }
            other => panic!("expected winning callback, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_pasted_callback_resolves_the_login_once_and_only_with_its_state() {
        let mut server = CallbackServer::bind(&ephemeral_spec(), "GOOD".to_string())
            .await
            .expect("bind");
        let pasted = server.pasted();
        for wrong in [
            "THECODE",
            "http://localhost/callback?code=x",
            "http://localhost/callback?code=x&state=BAD",
        ] {
            assert!(pasted.accept(wrong).is_err(), "{wrong}");
        }
        let address =
            " http://localhost/callback?code=THECODE&state=GOOD&iss=https%3A%2F%2Fa.test#x\n";
        pasted.accept(address).unwrap();
        assert!(pasted.accept(address).is_err());
        let resp = get(port_of(&server), "/callback?code=LATE&state=GOOD").await;
        assert_eq!(status_and_body(&resp).0, 409);
        match server.next_result().await.expect("result") {
            CallbackResult::Ok { code, iss, .. } => {
                assert_eq!(code, "THECODE");
                assert_eq!(iss.as_deref(), Some("https://a.test"));
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn missing_code_is_error() {
        let mut server = CallbackServer::bind(&ephemeral_spec(), "S".to_string())
            .await
            .expect("bind");
        let port = port_of(&server);
        let resp = get(port, "/callback?state=S").await;
        let (status, body) = status_and_body(&resp);
        assert_eq!(status, 500);
        assert!(body.contains("missing authorization code"), "body: {body}");
        match server.next_result().await.expect("result") {
            CallbackResult::Err(msg) => {
                assert!(msg.contains("missing authorization code"), "msg: {msg}")
            }
            other => panic!("expected Err, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn favicon_returns_404_without_consuming_flow() {
        let mut server = CallbackServer::bind(&ephemeral_spec(), "S".to_string())
            .await
            .expect("bind");
        let port = port_of(&server);
        // Browser favicon probe: 404.
        assert_eq!(status_and_body(&get(port, "/favicon.ico").await).0, 404);
        // The flow must still be live — a subsequent valid callback resolves.
        let resp = get(port, "/callback?code=C&state=S").await;
        let (status, _body) = status_and_body(&resp);
        assert_eq!(status, 200);
        match server.next_result().await.expect("result") {
            CallbackResult::Ok { code, state, .. } => {
                assert_eq!(code, "C");
                assert_eq!(state, "S");
            }
            other => panic!("expected Ok after favicon, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn launch_redirects_then_503_after_clear() {
        let server = CallbackServer::bind(&ephemeral_spec(), "S".to_string())
            .await
            .expect("bind");
        server.set_pending_url("https://example.test/authorize?x=1".to_string());
        let port = port_of(&server);
        let resp = get(port, "/launch").await;
        assert!(
            resp.starts_with("HTTP/1.1 302"),
            "expected 302, got: {resp}"
        );
        assert!(
            resp.contains("Location: https://example.test/authorize?x=1"),
            "missing Location: {resp}"
        );
        server.clear_pending();
        let resp = get(port, "/launch").await;
        assert!(
            resp.starts_with("HTTP/1.1 503"),
            "expected 503 after clear_pending, got: {resp}"
        );
    }

    #[tokio::test]
    async fn browser_response_is_independent_of_resolution() {
        // Never consume next_result: the browser must still receive its full
        // response without a waiting receiver. The barrier test above separately
        // proves that publication cannot precede the response write/flush.
        let server = CallbackServer::bind(&ephemeral_spec(), "S".to_string())
            .await
            .expect("bind");
        let port = port_of(&server);
        let resp = get(port, "/callback?code=C&state=S").await;
        let (status, body) = status_and_body(&resp);
        assert_eq!(status, 200);
        assert!(body.contains("login complete"));
        // Intentionally drop without resolving.
        drop(server);
    }
}
