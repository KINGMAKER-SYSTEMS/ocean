use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::artifacts::SharedArtifacts;
use crate::output_meta::OutputMeta;
use crate::types::{AgentTool, AgentToolResult};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

/// Fetch a URL and return a coarse text representation of the response body.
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
        json!({"type":"object","properties":{"url":{"type":"string","description":"Absolute URL to fetch"},"max_chars":{"type":"integer","default":8000}},"required":["url"]})
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        let url = args
            .get("url")
            .and_then(Value::as_str)
            .ok_or("missing 'url'")?
            .to_string();
        let max_chars = args
            .get("max_chars")
            .and_then(Value::as_u64)
            .unwrap_or(8000) as usize;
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
        // reqwest reports the decoded length when known. Do not trust a raw
        // Content-Length header for a potentially decoded response.
        let known_over_cap = resp
            .content_length()
            .is_some_and(|len| len > self.max_body_bytes as u64);
        let mut body = Vec::new();
        let capture = loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    let room = self.max_body_bytes.saturating_sub(body.len());
                    body.extend_from_slice(&chunk[..chunk.len().min(room)]);
                    if chunk.len() > room || (chunk.len() == room && known_over_cap) {
                        break "over-cap";
                    }
                    // At equality without a known larger length, EOF proves
                    // an exact fit; another nonempty chunk proves overflow.
                    // The original request timeout also bounds this probe.
                }
                Ok(None) => break "complete",
                Err(e) => {
                    if body.is_empty() {
                        return Err(format!("fetch {url}: reading body: {e}; full recovery unavailable (body capture interrupted)"));
                    }
                    break "interrupted";
                }
            }
        };
        // Rendering never modifies the original bytes: the artifact receives
        // the exact decoded body, not the transformed or truncated text.
        let raw_len = body.len();
        let stripped = strip_html(&String::from_utf8_lossy(&body));
        // Stay below the runtime's generic transcript cap even when the
        // caller asks for a very large preview. The original body is separate.
        let excerpt = truncate_to_budget(
            &stripped,
            max_chars.min(crate::capability::SPILL_THRESHOLD_BYTES),
        );
        let range = format!(
            "rendered text bytes [0, {}) of {} from captured body",
            excerpt.len(),
            stripped.len()
        );
        let recovery = if capture != "complete" {
            "full recovery unavailable (body was not completely captured)".to_string()
        } else if let Some(id) = self.artifacts.as_ref().and_then(|artifacts| {
            let mut store = artifacts.lock().ok()?;
            let id = store.put_bytes("web_fetch", body);
            // Retention bounds may evict even this insertion.
            store.get(&id).map(|_| id)
        }) {
            format!(
                "exact body retained: read artifact://{id} with byte_offset=0 (offsets index raw decoded body bytes, not rendered text)"
            )
        } else {
            "full recovery unavailable (artifact store unavailable)".to_string()
        };
        let result = AgentToolResult::text(format!(
            "GET {url} [{status}]\n{excerpt}\n[excerpt: {range}; response body capture: {capture}, {raw_len} bytes; {recovery}]"
        ));
        // Don't let generic spilling advertise a second, misleading full
        // output artifact containing only the rendered preview.
        Ok(if capture == "complete" {
            result.bounded()
        } else {
            result.with_output_meta(OutputMeta::capture_failed(capture))
        })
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

fn truncate_to_budget(s: &str, max_chars: usize) -> &str {
    let mut cut = max_chars.min(s.len());
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    &s[..cut]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability::{BuiltinProvider, CapabilityRegistry, SessionContext};
    use base64::Engine as _;
    use std::sync::Arc;
    use std::time::Instant;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    // Read the request headers before sending the fixture response, so closing
    // a socket with an incomplete body is a clean EOF rather than a reset.
    async fn serve(listener: TcpListener, response: &[u8]) {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(sock.read_u8().await.unwrap());
        }
        sock.write_all(response).await.unwrap();
        sock.shutdown().await.unwrap();
    }

    async fn fetch(tool: &dyn AgentTool, response: &[u8], max_chars: usize) -> AgentToolResult {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (_, result) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(
                serve(listener, response),
                tool.execute(
                    "t",
                    json!({"url":format!("http://{addr}/"), "max_chars":max_chars})
                )
            )
        })
        .await
        .expect("loopback fixture timed out");
        result.unwrap()
    }

    fn fixture_response(body: &[u8], length: usize) -> Vec<u8> {
        let mut response =
            format!("HTTP/1.1 200 OK\r\ncontent-length: {length}\r\n\r\n").into_bytes();
        response.extend_from_slice(body);
        response
    }

    fn body_artifact_path(result: &AgentToolResult) -> &str {
        result.content[0]
            .as_text()
            .unwrap()
            .split_once("exact body retained: read ")
            .expect("real artifact URI")
            .1
            .split_whitespace()
            .next()
            .unwrap()
    }

    #[test]
    fn truncate_never_splits_utf8() {
        assert_eq!(truncate_to_budget(&"é".repeat(10), 5), "éé");
        assert_eq!(truncate_to_budget("hi", 100), "hi");
        assert_eq!(truncate_to_budget("abcdef", 3), "abc");
        assert_eq!(truncate_to_budget("é", 1), "");
    }

    #[tokio::test]
    async fn hung_server_times_out_instead_of_hanging_the_turn() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((sock, _)) = listener.accept().await {
                tokio::time::sleep(Duration::from_secs(60)).await;
                drop(sock);
            }
        });
        let tool = WebFetchTool::with_limits(
            Duration::from_millis(300),
            Duration::from_millis(300),
            DEFAULT_MAX_BODY_BYTES,
        );
        let start = Instant::now();
        let err = tool
            .execute("t", json!({"url":format!("http://{addr}/")}))
            .await
            .unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(err.contains("fetch"));
    }

    #[tokio::test]
    async fn oversized_body_is_capped_not_buffered_whole() {
        for chunked in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let cap = 16 * 1024;
            let prefix = "0123456789abcdef".repeat(cap / 16);
            let sentinel = "OVER_CAP_SENTINEL_MUST_NOT_BE_RETAINED";
            let url = format!("http://{addr}/big");
            let timeout = Duration::from_secs(5);
            let store = crate::artifacts::new_shared();
            let tool =
                WebFetchTool::with_limits(timeout, timeout, cap).with_artifacts(store.clone());
            let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = tokio::sync::oneshot::channel();

            let server = async {
                let (mut sock, _) = listener.accept().await.unwrap();
                let body = format!("{prefix}{sentinel}");
                // Leave one advertised byte unsent, so discarding excess and
                // waiting for EOF or the request deadline cannot pass this test.
                let response = if chunked {
                    // Leave the chunked response unterminated, too.
                    format!("HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n{cap:x}\r\n{prefix}\r\n{:x}\r\n{sentinel}\r\n", sentinel.len()).into_bytes()
                } else {
                    fixture_response(body.as_bytes(), body.len() + 1)
                };
                sock.write_all(&response).await.unwrap();
                ready_tx.send(()).unwrap();
                let _ = release_rx.await;
            };
            let fetch = async {
                let (result, ready) = tokio::join!(
                    tool.execute("t", json!({"url": url, "max_chars": cap * 2})),
                    ready_rx,
                );
                ready.expect("server must supply the cap-sized prefix and sentinel");
                release_tx.send(()).unwrap();
                result
            };
            // Both futures are dropped on timeout, so no server is leaked.
            let (_, result) = tokio::time::timeout(Duration::from_secs(2), async {
                tokio::join!(server, fetch)
            })
            .await
            .expect("fetch must stop at the cap, before its five-second timeout or EOF");
            let result = result.unwrap();
            let text = result.content[0].as_text().unwrap();
            assert!(!text.contains(sentinel));
            assert_eq!(
            text,
            format!("GET {url} [200 OK]\n{prefix}\n[excerpt: rendered text bytes [0, {cap}) of {cap} from captured body; response body capture: over-cap, {cap} bytes; full recovery unavailable (body was not completely captured)]")
        );
            assert_eq!(
                result
                    .output_meta()
                    .unwrap()
                    .capture_failure
                    .as_ref()
                    .unwrap()
                    .reason,
                "over-cap"
            );
            assert!(store.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn exact_cap_with_and_without_known_length_is_complete() {
        let body = b"0123456789abcdef";
        let store = crate::artifacts::new_shared();
        let tool =
            WebFetchTool::with_limits(Duration::from_secs(5), Duration::from_secs(5), body.len())
                .with_artifacts(store.clone());
        let chunked = b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n10\r\n0123456789abcdef\r\n0\r\n\r\n";
        for response in [fixture_response(body, body.len()).as_slice(), chunked] {
            let result = fetch(&tool, response, 100).await;
            let text = result.content[0].as_text().unwrap();
            assert!(
                text.contains("response body capture: complete, 16 bytes"),
                "{text}"
            );
            let id = body_artifact_path(&result)
                .strip_prefix("artifact://")
                .unwrap();
            assert_eq!(store.lock().unwrap().get(id).unwrap().bytes, body);
        }
    }

    #[tokio::test]
    async fn interrupted_body_is_not_recoverable_even_at_the_cap() {
        let store = crate::artifacts::new_shared();
        let tool = WebFetchTool::with_limits(Duration::from_secs(5), Duration::from_secs(5), 4)
            .with_artifacts(store.clone());
        // Both an early EOF before the cap and chunked EOF at equality
        // without a terminal chunk are interrupted, not complete.
        let chunked = b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n4\r\npart\r\n";
        for response in [fixture_response(b"par", 8).as_slice(), chunked] {
            let captured = if response == chunked { "part" } else { "par" };
            let result = fetch(&tool, response, 100).await;
            let text = result.content[0].as_text().unwrap();
            assert!(text.contains(&format!("\n{captured}\n")), "{text}");
            assert!(
                text.contains(&format!(
                    "response body capture: interrupted, {} bytes",
                    captured.len()
                )),
                "{text}"
            );
            assert!(text.contains("full recovery unavailable"), "{text}");
            assert!(!text.contains("artifact://"), "{text}");
            assert_eq!(
                result
                    .output_meta()
                    .unwrap()
                    .capture_failure
                    .as_ref()
                    .unwrap()
                    .reason,
                "interrupted"
            );
        }
        assert!(store.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn unicode_excerpt_reports_rendered_byte_range_not_raw_offsets() {
        let body = "<p>ééé</p>".as_bytes();
        let result = fetch(&WebFetchTool::new(), &fixture_response(body, body.len()), 5).await;
        let text = result.content[0].as_text().unwrap();
        assert!(
            text.contains("\néé\n[excerpt: rendered text bytes [0, 4) of 6 from captured body"),
            "{text}"
        );
        assert!(text.contains(&format!(
            "response body capture: complete, {} bytes",
            body.len()
        )));
        assert!(text.contains("full recovery unavailable (artifact store unavailable)"));
        assert!(!text.contains("artifact://"));
    }

    fn assert_binary_range(result: &AgentToolResult, body: &[u8], offset: usize) {
        let raw = result.content[0].as_text().unwrap();
        let (header, encoded) = raw.split_once('\n').unwrap();
        assert_eq!(
            header,
            format!(
                "[bytes {offset}-{} of {} · content_encoding: base64]",
                body.len(),
                body.len()
            )
        );
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap(),
            body[offset..]
        );
    }

    #[tokio::test]
    async fn registered_fetch_binary_body_round_trips_through_read_after_restart() {
        let state = tempfile::tempdir().unwrap();
        let ctx = SessionContext {
            cwd: state.path().to_path_buf(),
            session_id: Some("fetch-session".into()),
            artifacts: true,
            ..Default::default()
        };
        let body = b"<p>\xff\0\xe2\x82\xac</p>\r\n";
        let path = {
            let registry = CapabilityRegistry::new(vec![Arc::new(
                BuiltinProvider::with_artifact_state(state.path()),
            )]);
            let tools = registry.tools_for_session(&ctx).await;
            let fetch_tool = tools.iter().find(|t| t.name() == "web_fetch").unwrap();
            let result = fetch(fetch_tool.as_ref(), &fixture_response(body, body.len()), 4).await;
            let text = result.content[0].as_text().unwrap();
            assert!(
                text.contains("offsets index raw decoded body bytes, not rendered text"),
                "{text}"
            );
            let path = body_artifact_path(&result).to_string();
            let read = tools.iter().find(|t| t.name() == "read").unwrap();
            let result = read
                .execute("r", json!({"path": path, "byte_offset":0}))
                .await
                .unwrap();
            assert_binary_range(&result, body, 0);
            path
        };
        let registry = CapabilityRegistry::new(vec![Arc::new(
            BuiltinProvider::with_artifact_state(state.path()),
        )]);
        let tools = registry.tools_for_session(&ctx).await;
        let read = tools.iter().find(|t| t.name() == "read").unwrap();
        // Use an actual nonzero raw byte offset, including invalid UTF-8.
        let result = read
            .execute("r", json!({"path": path, "byte_offset":3}))
            .await
            .unwrap();
        assert_binary_range(&result, body, 3);

        // Profile-off and unbound runs must not advertise a session recovery URI.
        for ctx in [
            SessionContext {
                artifacts: false,
                ..ctx.clone()
            },
            SessionContext {
                session_id: None,
                ..ctx
            },
        ] {
            let tools = registry.tools_for_session(&ctx).await;
            let fetch_tool = tools.iter().find(|t| t.name() == "web_fetch").unwrap();
            let result = fetch(fetch_tool.as_ref(), &fixture_response(body, body.len()), 4).await;
            let text = result.content[0].as_text().unwrap();
            assert!(
                text.contains("full recovery unavailable (artifact store unavailable)"),
                "{text}"
            );
            assert!(!text.contains("artifact://"));
        }
    }
}
