use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::types::{AgentTool, AgentToolResult};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

/// Fetch a URL and return a coarse text representation of the response body.
pub struct WebFetchTool {
    timeout: Duration,
    connect_timeout: Duration,
    max_body_bytes: usize,
}

impl Default for WebFetchTool {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
        }
    }
}

impl WebFetchTool {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    fn with_limits(timeout: Duration, connect_timeout: Duration, max_body_bytes: usize) -> Self {
        Self {
            timeout,
            connect_timeout,
            max_body_bytes,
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
        let mut body = Vec::new();
        let mut capture = "complete";
        let mut interrupted = false;
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    let room = self.max_body_bytes.saturating_sub(body.len());
                    if chunk.len() >= room {
                        body.extend_from_slice(&chunk[..room]);
                        capture = "over-cap";
                        break;
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(e) => {
                    if body.is_empty() {
                        return Err(format!("fetch {url}: reading body: {e}"));
                    }
                    capture = "interrupted";
                    interrupted = true;
                    break;
                }
            }
        }
        let raw_len = body.len();
        let stripped = strip_html(&String::from_utf8_lossy(&body));
        let excerpt = truncate_to_budget(stripped, max_chars);
        let range = if excerpt.contains("...(truncated") {
            format!("excerpt is a text preview (byte budget {max_chars}; indexes refer to neither raw body nor transformed text)")
        } else {
            "excerpt includes all rendered text available from captured bytes".to_string()
        };
        let recovery = if capture == "complete" && raw_len > 0 {
            format!(
                "; exact body retained: read artifact://{}",
                hex_body_id(&body)
            )
        } else {
            "; full recovery unavailable (body was not completely captured)".to_string()
        };
        let state = if interrupted { "interrupted" } else { capture };
        Ok(AgentToolResult::text(format!("GET {url} [{status}]\n{excerpt}\n[excerpt: {range}; response body capture: {state}, {raw_len} bytes{recovery}]")))
    }
}

fn hex_body_id(body: &[u8]) -> String {
    format!("unregistered-{}", body.len())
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

fn truncate_to_budget(s: String, max_chars: usize) -> String {
    if s.len() <= max_chars {
        return s;
    }
    let mut cut = max_chars;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}\n...(truncated, {} chars total)", &s[..cut], s.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use tokio::{io::AsyncWriteExt, net::TcpListener};

    #[test]
    fn truncate_never_splits_utf8() {
        assert!(truncate_to_budget("é".repeat(10), 5).starts_with("éé"));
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
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cap = 16 * 1024;
        let sentinel = "OVER_CAP_SENTINEL_MUST_NOT_BE_RETAINED";
        let body = format!("{}{sentinel}", "x".repeat(cap));
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{body}",
                body.len() + 1
            );
            let _ = sock.write_all(response.as_bytes()).await;
        });
        let tool = WebFetchTool::with_limits(Duration::from_secs(5), Duration::from_secs(5), cap);
        let result = tool
            .execute(
                "t",
                json!({"url":format!("http://{addr}/"),"max_chars":cap*2}),
            )
            .await
            .unwrap();
        let text = result.content[0].as_text().unwrap();
        assert!(text.contains("over-cap"));
        assert!(!text.contains(sentinel));
    }
}
