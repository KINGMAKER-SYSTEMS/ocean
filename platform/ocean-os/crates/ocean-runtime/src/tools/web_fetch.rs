use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::artifacts::SharedArtifacts;
use crate::output_meta::{OutputMeta, Range, Recovery, RecoveryUnavailable, RenderedExcerpt};
use crate::types::{AgentTool, AgentToolResult};

/// Total wall-clock deadline for one fetch — connect + headers + body. The turn
/// timeout only bounds the provider stream, NOT tool execution, so without this
/// a hung server (or a tar-pit) froze the whole turn until a manual cancel.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// Connect-phase deadline (DNS + TCP + TLS), tighter than the total.
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Max response-body bytes buffered in memory. The body is streamed chunk by
/// chunk and reading STOPS on evidence of overflow — a multi-GB file or an
/// endless streaming endpoint cannot grow daemon RAM without bound. 2 MiB is
/// orders of magnitude above the default 8 KB excerpt returned to the model.
const DEFAULT_MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

/// Fetch a URL and return a coarse text representation of the response body.
/// Very intentionally simple: strips HTML tags by removing `<...>` sequences,
/// collapses whitespace, and truncates to a sensible size. For richer parsing,
/// upstream callers can install a custom tool.
pub struct WebFetchTool {
    timeout: Duration,
    connect_timeout: Duration,
    max_body_bytes: usize,
    artifacts: Option<SharedArtifacts>,
}

impl Default for WebFetchTool {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            artifacts: None,
        }
    }
}

impl WebFetchTool {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn with_artifacts(mut self, artifacts: SharedArtifacts) -> Self {
        self.artifacts = Some(artifacts);
        self
    }

    /// Test seam: shrink the deadlines/cap so hang- and flood-scenarios run in
    /// milliseconds instead of the production 30s/2MiB.
    #[cfg(test)]
    fn with_limits(timeout: Duration, connect_timeout: Duration, max_body_bytes: usize) -> Self {
        Self {
            timeout,
            connect_timeout,
            max_body_bytes,
            artifacts: None,
        }
    }
}

#[async_trait]
impl AgentTool for WebFetchTool {
    fn name(&self) -> &str {
        "web_fetch"
    }
    fn concurrency(&self) -> crate::types::Concurrency {
        crate::types::Concurrency::Shared
    }
    fn description(&self) -> &str {
        "Fetch a URL via HTTPS and return a text-only excerpt of the response body. Use for documentation pages, GitHub READMEs, status checks, etc."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": {"type": "string", "description": "Absolute URL to fetch"},
                "max_chars": {"type": "integer", "default": 8000, "description": "Rendered excerpt UTF-8 byte budget (up to 24000 bytes)"}
            },
            "required": ["url"]
        })
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        let url = args
            .get("url")
            .and_then(|v| v.as_str())
            .ok_or("missing 'url'")?
            .to_string();
        let max_chars = args
            .get("max_chars")
            .and_then(|v| v.as_u64())
            .unwrap_or(8000) as usize;

        // The client-level timeout is a TOTAL deadline: it keeps counting while
        // the body streams, so a slow-drip body can't extend the fetch forever.
        let client = reqwest::Client::builder()
            .timeout(self.timeout)
            .connect_timeout(self.connect_timeout)
            .build()
            .map_err(|e| format!("fetch {url}: building client: {e}"))?;
        let mut resp = client
            .get(&url)
            .header("user-agent", "pi-coding-agent/1.0")
            .send()
            .await
            .map_err(|e| format!("fetch {url}: {e}"))?;
        let status = resp.status();

        // Retain at most the cap. An exact-fit chunk is not evidence of
        // overflow: if the decoded length is unknown, wait only for EOF or the
        // first extra byte (under the same total request timeout).
        let content_length = resp.content_length();
        let mut body: Vec<u8> = Vec::new();
        let capture_failure = loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    let room = self.max_body_bytes - body.len();
                    if chunk.len() > room {
                        body.extend_from_slice(&chunk[..room]);
                        break Some("body_cap_exceeded");
                    }
                    body.extend_from_slice(&chunk);
                    if body.len() == self.max_body_bytes
                        && content_length.is_some_and(|len| len > body.len() as u64)
                    {
                        break Some("body_cap_exceeded");
                    }
                }
                Ok(None) => break None,
                Err(e) => {
                    if body.is_empty() {
                        return Err(format!(
                            "fetch {url}: reading body: {e}; full raw body unavailable"
                        ));
                    }
                    break Some("body_interrupted");
                }
            }
        };
        drop(resp);
        // Rendering does not modify the captured bytes. Store the original
        // allocation, not a lossily decoded or stripped copy of the response.
        let stripped = strip_html(&String::from_utf8_lossy(&body));
        let captured_rendered_bytes = stripped.len();
        let captured_body_bytes = body.len();
        // Leave space below the transcript cap for the short recovery footer.
        // The header is display-only; the actual request URL is unchanged.
        let mut display_url = url;
        if display_url.len() > 4096 {
            truncate_to_budget(&mut display_url, 4096);
            display_url.push_str("...");
        }
        let header = format!("GET {display_url} [{status}]");
        let mut excerpt = stripped;
        truncate_to_budget(
            &mut excerpt,
            max_chars.min(crate::capability::SPILL_THRESHOLD_BYTES),
        );
        let raw_body_recovery = if capture_failure.is_some() {
            Recovery::Unavailable {
                reason: RecoveryUnavailable::CaptureFailed,
            }
        } else {
            self.artifacts
                .as_ref()
                .and_then(|store| store.lock().ok())
                .and_then(|mut store| {
                    let id = store.put_bytes(self.name(), body);
                    store.get(&id).map(|_| id)
                })
                .map_or(
                    Recovery::Unavailable {
                        reason: RecoveryUnavailable::StoreUnavailable,
                    },
                    |id| Recovery::Artifact { id },
                )
        };
        let meta = OutputMeta::for_rendered_excerpt(
            RenderedExcerpt {
                shown_rendered_bytes: Range {
                    start: 0,
                    end: excerpt.len(),
                },
                captured_rendered_bytes,
                captured_body_bytes,
                raw_body_recovery,
            },
            capture_failure,
        );
        Ok(AgentToolResult::text(format!("{header}\n{excerpt}")).with_output_meta(meta))
    }
}

fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    let mut last_ws = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                if !last_ws {
                    out.push(' ');
                    last_ws = true;
                }
            }
            c if in_tag => {
                let _ = c;
            }
            c if c.is_whitespace() => {
                if !last_ws {
                    out.push(' ');
                    last_ws = true;
                }
            }
            c => {
                out.push(c);
                last_ws = false;
            }
        }
    }
    out.trim().to_string()
}

/// Keep the prefix within the existing UTF-8 byte budget (despite the
/// historical max_chars argument name). Metadata describes the actual range.
fn truncate_to_budget(s: &mut String, max_chars: usize) {
    let mut cut = max_chars.min(s.len());
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    s.truncate(cut);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    #[test]
    fn truncate_never_splits_a_utf8_char() {
        // 20 bytes of 'é' (2 bytes each); a byte budget of 5 lands mid-char.
        // Pre-fix this panicked; now it walks back to byte 4.
        let mut s = "é".repeat(10);
        truncate_to_budget(&mut s, 5);
        assert_eq!(s, "éé");
        truncate_to_budget(&mut s, 100);
        assert_eq!(s, "éé");
        truncate_to_budget(&mut s, 1);
        assert!(s.is_empty());
    }

    /// A server that accepts and then never responds must NOT hang the turn:
    /// the fetch errors out within the tool's own deadline. Pre-fix, the
    /// default reqwest client had NO timeout and this hung forever (the turn
    /// timeout only bounds the provider stream, not tools).
    #[tokio::test]
    async fn hung_server_times_out_instead_of_hanging_the_turn() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Accept connections but never write a byte.
        tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    break;
                };
                // Hold the socket open, silent, far longer than the test.
                tokio::spawn(async move {
                    let _sock = sock;
                    tokio::time::sleep(Duration::from_secs(60)).await;
                });
            }
        });

        let tool = WebFetchTool::with_limits(
            Duration::from_millis(300),
            Duration::from_millis(300),
            DEFAULT_MAX_BODY_BYTES,
        );
        let start = Instant::now();
        let err = tool
            .execute("t", json!({ "url": format!("http://{addr}/") }))
            .await
            .expect_err("a silent server must produce a fetch error, not hang");
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "fetch must fail within the tool deadline, took {:?}",
            start.elapsed()
        );
        assert!(err.contains("fetch"), "error names the fetch: {err}");
    }

    /// A response body larger than the cap is read only up to the cap — memory
    /// stays bounded and the result carries an explicit cap note. Pre-fix,
    /// `resp.text().await` buffered the ENTIRE body (a multi-GB download or an
    /// endless stream grew daemon RAM without bound).
    #[tokio::test]
    async fn oversized_body_is_capped_not_buffered_whole() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cap = 16 * 1024;
        let prefix = "0123456789abcdef".repeat(cap / 16);
        let sentinel = "OVER_CAP_SENTINEL_MUST_NOT_BE_RETAINED";
        let url = format!("http://{addr}/big");
        let fetch_timeout = Duration::from_secs(5);
        let store = crate::artifacts::new_shared();
        let tool = WebFetchTool::with_limits(fetch_timeout, fetch_timeout, cap)
            .with_artifacts(store.clone());
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();

        let server = async {
            let (mut sock, _) = listener.accept().await.unwrap();
            let body = format!("{prefix}{sentinel}");
            // Leave one advertised byte unsent: even a reader that discards
            // excess bytes cannot finish by reaching EOF/content-length.
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\ncontent-type: text/plain\r\n\r\n{body}",
                body.len() + 1
            );
            sock.write_all(response.as_bytes()).await.unwrap();
            ready_tx.send(()).unwrap();
            // Keep the response incomplete until the fetch has returned.
            let _ = release_rx.await;
        };
        let fetch = async {
            let (result, ready) = tokio::join!(
                tool.execute("t", json!({ "url": url, "max_chars": cap * 2 })),
                ready_rx,
            );
            ready.expect("server must supply the cap-sized prefix and sentinel");
            release_tx.send(()).unwrap();
            result
        };
        // Bound the entire fixture, including accept/write/synchronization and
        // cleanup. Both futures are dropped on timeout, so no server is leaked.
        let (_, result) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(server, fetch)
        })
        .await
        .expect("fetch must stop at the cap, before its five-second timeout or EOF");
        let res = result.expect("a capped download must still succeed");
        let text = res.content[0].as_text().unwrap();
        assert!(
            !text.contains(sentinel),
            "over-cap bytes must not be retained"
        );
        assert_eq!(text, format!("GET {url} [200 OK]\n{prefix}"));
        assert_incomplete(&res, "body_cap_exceeded", cap);
        assert!(store.lock().unwrap().is_empty());
    }

    fn assert_incomplete(result: &AgentToolResult, reason: &str, captured: usize) {
        let meta = result.output_meta().unwrap();
        assert!(!meta.complete);
        assert_eq!(meta.capture_failure.as_ref().unwrap().reason, reason);
        let excerpt = meta.rendered_excerpt.as_ref().unwrap();
        assert_eq!(excerpt.captured_body_bytes, captured);
        assert_eq!(
            excerpt.raw_body_recovery,
            Recovery::Unavailable {
                reason: RecoveryUnavailable::CaptureFailed
            }
        );
        assert!(meta.footer().unwrap().contains("full raw body unavailable"));
    }

    // Supply one response, with no external requests or second fetch. Read the
    // request first so closing the socket cannot reset unread request bytes.
    async fn response_url(response: Vec<u8>) -> (String, tokio::task::JoinHandle<()>) {
        use tokio::io::AsyncReadExt;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(sock.read_u8().await.unwrap());
            }
            sock.write_all(&response).await.unwrap();
            sock.shutdown().await.unwrap();
        });
        (format!("http://{addr}/"), server)
    }

    fn response(body: &[u8], advertised: usize) -> Vec<u8> {
        let mut response =
            format!("HTTP/1.1 200 OK\r\ncontent-length: {advertised}\r\n\r\n").into_bytes();
        response.extend_from_slice(body);
        response
    }

    #[tokio::test]
    async fn exact_cap_is_complete_with_known_or_chunked_length() {
        let body = b"<p>hello</p>";
        for wire in [
            response(body, body.len()),
            b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\nc\r\n<p>hello</p>\r\n0\r\n\r\n"
                .to_vec(),
        ] {
            let (url, server) = response_url(wire).await;
            let timeout = Duration::from_secs(2);
            let store = crate::artifacts::new_shared();
            let tool = WebFetchTool::with_limits(timeout, timeout, body.len())
                .with_artifacts(store.clone());
            let result = tool.execute("t", json!({"url": url})).await.unwrap();
            server.await.unwrap();
            let meta = result.output_meta().unwrap();
            assert!(meta.complete);
            assert!(meta.capture_failure.is_none());
            let excerpt = meta.rendered_excerpt.as_ref().unwrap();
            assert_eq!(excerpt.captured_body_bytes, body.len());
            let Recovery::Artifact { id } = &excerpt.raw_body_recovery else {
                panic!("exact fit must be recoverable");
            };
            assert_eq!(store.lock().unwrap().get(id).unwrap().bytes, body);
        }
    }

    #[tokio::test]
    async fn stalled_exact_cap_chunk_is_incomplete() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cap = 4;
        let timeout = Duration::from_millis(300);
        let tool = WebFetchTool::with_limits(timeout, timeout, cap);
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            sock.write_all(b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n4\r\nbody\r\n")
                .await
                .unwrap();
            // No terminating chunk: receiving exactly cap bytes does not
            // establish that the body is complete.
            std::future::pending::<()>().await;
        });
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            tool.execute("t", json!({"url": format!("http://{addr}/")})),
        )
        .await
        .expect("stalled response must return at its own deadline")
        .unwrap();
        server.abort();
        assert_incomplete(&result, "body_interrupted", cap);
    }

    #[tokio::test]
    async fn interrupted_body_is_not_over_cap() {
        let body = b"partial body";
        let (url, server) = response_url(response(body, body.len() + 10)).await;
        let timeout = Duration::from_secs(2);
        let store = crate::artifacts::new_shared();
        let tool = WebFetchTool::with_limits(timeout, timeout, 1024).with_artifacts(store.clone());
        let result = tool
            .execute("t", json!({"url": url, "max_chars": 4}))
            .await
            .unwrap();
        server.await.unwrap();
        assert_incomplete(&result, "body_interrupted", body.len());
        let excerpt = result
            .output_meta()
            .unwrap()
            .rendered_excerpt
            .as_ref()
            .unwrap();
        assert_eq!(excerpt.shown_rendered_bytes, Range { start: 0, end: 4 });
        assert_eq!(excerpt.captured_rendered_bytes, body.len());
        assert!(store.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn registered_binary_body_round_trip_and_unicode_excerpt() {
        use crate::capability::{BuiltinProvider, CapabilityRegistry, SessionContext};
        use std::sync::Arc;

        let state = tempfile::tempdir().unwrap();
        let ctx = SessionContext {
            artifacts: true,
            session_id: Some("web-fetch-test".into()),
            ..Default::default()
        };
        let registry = CapabilityRegistry::new(vec![Arc::new(
            BuiltinProvider::with_artifact_state(state.path()),
        )]);
        let tools = registry.tools_for_session(&ctx).await;
        let fetch = tools
            .iter()
            .find(|tool| tool.name() == "web_fetch")
            .unwrap();
        let body = b"<p>\xc3\xa9\xc3\xa9\xc3\xa9</p>\xff\0\r\n";
        let (url, server) = response_url(response(body, body.len())).await;
        let result = fetch
            .execute("t", json!({"url": url, "max_chars": 5}))
            .await
            .unwrap();
        server.await.unwrap();
        assert_eq!(
            result.content[0].as_text().unwrap(),
            format!("GET {url} [200 OK]\néé")
        );
        let meta = result.output_meta().unwrap();
        assert!(!meta.complete);
        assert!(meta.capture_failure.is_none());
        let excerpt = meta.rendered_excerpt.as_ref().unwrap();
        assert_eq!(excerpt.shown_rendered_bytes, Range { start: 0, end: 4 });
        assert_eq!(excerpt.captured_rendered_bytes, 11);
        assert_eq!(excerpt.captured_body_bytes, body.len());
        let details = meta.clone().into_details(Value::Null);
        assert_eq!(
            details["meta"]["rendered_excerpt"]["shown_rendered_bytes"],
            json!({"start": 0, "end": 4})
        );
        assert!(details["meta"].get("capture_failure").is_none());
        assert!(details["meta"].get("truncation").is_none());
        let path = excerpt.raw_body_recovery.artifact_uri().unwrap();
        let footer = meta.footer().unwrap();
        assert!(footer.contains("raw body offsets, not rendered text"));
        assert!(footer.contains(&path));
        assert!(footer.len() <= crate::output_meta::MAX_FOOTER_BYTES);

        // Raw offsets start at zero, not the rendered excerpt end.
        let read = tools.iter().find(|tool| tool.name() == "read").unwrap();
        assert_binary_read(read.as_ref(), &path, body).await;

        // A recreated durable registry still resolves the same artifact.
        drop(tools);
        drop(registry);
        let registry = CapabilityRegistry::new(vec![Arc::new(
            BuiltinProvider::with_artifact_state(state.path()),
        )]);
        let tools = registry.tools_for_session(&ctx).await;
        let read = tools.iter().find(|tool| tool.name() == "read").unwrap();
        assert_binary_read(read.as_ref(), &path, body).await;
    }

    async fn assert_binary_read(read: &dyn AgentTool, path: &str, body: &[u8]) {
        use base64::Engine as _;
        let result = read
            .execute(
                "r",
                json!({
                    "path": path, "byte_offset": 0, "byte_limit": body.len()
                }),
            )
            .await
            .unwrap();
        let text = result.content[0].as_text().unwrap();
        let (header, data) = text.split_once('\n').unwrap();
        assert!(header.contains("content_encoding: base64"));
        assert!(header.contains(&format!("bytes 0-{} of {}", body.len(), body.len())));
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(data)
                .unwrap(),
            body
        );
    }

    #[tokio::test]
    async fn complete_body_without_store_reports_unavailable() {
        let body = b"hello";
        let (url, server) = response_url(response(body, body.len())).await;
        let result = WebFetchTool::new()
            .execute("t", json!({"url": url}))
            .await
            .unwrap();
        server.await.unwrap();
        let meta = result.output_meta().unwrap();
        assert!(meta.complete);
        assert!(meta.capture_failure.is_none());
        assert!(meta
            .footer()
            .unwrap()
            .contains("full raw body unavailable (store_unavailable)"));
    }
}
