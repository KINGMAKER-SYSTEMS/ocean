//! Adapter for the `brave_web_search` wire format of the configured
//! `@modelcontextprotocol/server-brave-search` integration.

use ocean_runtime::tools::citation::SourceCitation;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::time::{timeout_at, Instant};

use super::McpProvider;
use crate::{client::McpUnavailable, jsonrpc::RpcError, transport::http_failure_status};

const REMOTE_TOOL: &str = "brave_web_search";
const MAX_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_TITLE_BYTES: usize = 256;
const MAX_SNIPPET_BYTES: usize = 768;

#[derive(Debug, Clone, Copy)]
pub enum BraveSearchError {
    Unavailable,
    RateLimited,
    Malformed,
    Rejected,
}

#[derive(Serialize)]
pub struct BraveSearchHit {
    title: String,
    snippet: String,
    citation: SourceCitation,
}

impl McpProvider {
    pub async fn brave_web_search(
        &self,
        query: &str,
        count: usize,
        deadline: Instant,
    ) -> Result<Vec<BraveSearchHit>, BraveSearchError> {
        let client = timeout_at(deadline, self.tools.read())
            .await
            .map_err(|_| BraveSearchError::Unavailable)?
            .iter()
            .find(|tool| tool.remote_name == REMOTE_TOOL)
            .map(|tool| tool.client.clone())
            .ok_or(self.search_connection_error)?;
        let response = client
            .call_raw_tool(
                REMOTE_TOOL,
                json!({"query": query, "count": count}),
                deadline,
            )
            .await
            .map_err(|error| classify_mcp_error(&error))?;
        parse_response(&response, count)
    }
}

pub(super) fn classify_mcp_error(error: &anyhow::Error) -> BraveSearchError {
    if error.is::<McpUnavailable>() {
        return BraveSearchError::Unavailable;
    }
    if error.is::<serde_json::Error>() {
        return BraveSearchError::Malformed;
    }
    if let Some(status) = http_failure_status(error) {
        return classify_status(status);
    }
    if let Some(rpc) = error.downcast_ref::<RpcError>() {
        return match rpc.code {
            -32603 => rpc
                .data
                .as_ref()
                .and_then(|data| data.get("http_status"))
                .and_then(Value::as_i64)
                .map_or_else(|| classify_brave_error(&rpc.message), classify_status),
            status => classify_status(status),
        };
    }
    BraveSearchError::Rejected
}

fn parse_response(response: &Value, count: usize) -> Result<Vec<BraveSearchHit>, BraveSearchError> {
    let is_error = match response.get("isError") {
        None => false,
        Some(Value::Bool(value)) => *value,
        _ => return Err(BraveSearchError::Malformed),
    };
    let text = response
        .get("content")
        .and_then(Value::as_array)
        .and_then(|blocks| match blocks.as_slice() {
            [block] if block.get("type").and_then(Value::as_str) == Some("text") => {
                block.get("text").and_then(Value::as_str)
            }
            _ => None,
        });
    if is_error {
        // An unknown/ill-formed rejection is terminal. Only documented Brave
        // errors or typed MCP failures are eligible to send the query onward.
        return Err(text.map_or(BraveSearchError::Rejected, classify_brave_error));
    }
    let text = text
        .filter(|text| text.len() <= MAX_RESPONSE_BYTES)
        .ok_or(BraveSearchError::Malformed)?;
    if text.is_empty() {
        return Ok(Vec::new());
    }

    let records = text
        .strip_prefix("Title: ")
        .ok_or(BraveSearchError::Malformed)?;
    records
        .split("\n\nTitle: ")
        .take(count)
        .map(parse_hit)
        .collect()
}

fn parse_hit(record: &str) -> Result<BraveSearchHit, BraveSearchError> {
    let (heading, url) = record
        .rsplit_once("\nURL: ")
        .ok_or(BraveSearchError::Malformed)?;
    let (title, snippet) = heading
        .split_once("\nDescription: ")
        .ok_or(BraveSearchError::Malformed)?;
    Ok(BraveSearchHit {
        title: capped_text(title, MAX_TITLE_BYTES).to_string(),
        snippet: capped_text(snippet, MAX_SNIPPET_BYTES).to_string(),
        citation: SourceCitation::from_url(url).ok_or(BraveSearchError::Malformed)?,
    })
}

fn capped_text(text: &str, limit: usize) -> &str {
    let mut end = limit.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn classify_status(status: i64) -> BraveSearchError {
    match status {
        429 => BraveSearchError::RateLimited,
        500..=599 => BraveSearchError::Unavailable,
        _ => BraveSearchError::Rejected,
    }
}

fn classify_brave_error(message: &str) -> BraveSearchError {
    let first_line = capped_text(message, 256).lines().next().unwrap_or_default();
    let first_line = first_line.strip_prefix("Error: ").unwrap_or(first_line);
    match first_line {
        "Rate limit exceeded" => BraveSearchError::RateLimited,
        "fetch failed" => BraveSearchError::Unavailable,
        _ => first_line
            .strip_prefix("Brave API error: ")
            .and_then(|status| status.split_ascii_whitespace().next()?.parse().ok())
            .map_or(BraveSearchError::Rejected, classify_status),
    }
}

#[cfg(test)]
mod tests {
    use anyhow::anyhow;

    use super::*;

    fn hit_citation(url: &str) -> SourceCitation {
        SourceCitation::from_url(url).expect("fixture URL is valid")
    }

    fn text_response(text: &str) -> Value {
        json!({"content": [{"type": "text", "text": text}]})
    }

    #[test]
    fn capped_text_leaves_short_text_alone() {
        assert_eq!(capped_text("abc", 10), "abc");
        assert_eq!(capped_text("abc", 3), "abc");
        assert_eq!(capped_text("", 0), "");
    }

    #[test]
    fn capped_text_never_splits_a_multibyte_character() {
        // "é" is two bytes (1..3); a cap at 2 must back off to the boundary.
        assert_eq!(capped_text("aé", 2), "a");
        assert_eq!(capped_text("aé", 3), "aé");
        // "日" is three bytes; caps 1 and 2 both fall back to the empty prefix.
        assert_eq!(capped_text("日本", 1), "");
        assert_eq!(capped_text("日本", 4), "日");
        // Four-byte emoji.
        assert_eq!(capped_text("a😀b", 2), "a");
        assert_eq!(capped_text("a😀b", 5), "a😀");
    }

    #[test]
    fn parse_hit_reads_title_description_and_url() {
        let hit = parse_hit("Example\nDescription: A page\nURL: https://example.com/a")
            .expect("well-formed record");
        assert_eq!(hit.title, "Example");
        assert_eq!(hit.snippet, "A page");
        assert!(hit.citation == hit_citation("https://example.com/a"));
    }

    #[test]
    fn parse_hit_takes_url_from_the_last_url_line() {
        let hit = parse_hit(
            "Example\nDescription: see\nURL: https://old.example/\nURL: https://new.example/b",
        )
        .expect("well-formed record");
        assert_eq!(hit.snippet, "see\nURL: https://old.example/");
        assert!(hit.citation == hit_citation("https://new.example/b"));
    }

    #[test]
    fn parse_hit_rejects_missing_url_description_and_bad_url_as_malformed() {
        assert!(matches!(
            parse_hit("Example\nDescription: A page"),
            Err(BraveSearchError::Malformed)
        ));
        assert!(matches!(
            parse_hit("Example\nURL: https://example.com/"),
            Err(BraveSearchError::Malformed)
        ));
        assert!(matches!(
            parse_hit("Example\nDescription: A page\nURL: https://exa mple.com/"),
            Err(BraveSearchError::Malformed)
        ));
    }

    #[test]
    fn parse_hit_caps_title_and_snippet_bytes() {
        let record = format!(
            "{}\nDescription: {}\nURL: https://example.com/",
            "t".repeat(MAX_TITLE_BYTES + 10),
            "s".repeat(MAX_SNIPPET_BYTES + 10)
        );
        let hit = parse_hit(&record).expect("well-formed record");
        assert_eq!(hit.title.len(), MAX_TITLE_BYTES);
        assert_eq!(hit.snippet.len(), MAX_SNIPPET_BYTES);
    }

    #[test]
    fn parse_response_returns_empty_hits_for_empty_text() {
        let hits = parse_response(&text_response(""), 5).expect("empty text");
        assert!(hits.is_empty());
    }

    #[test]
    fn parse_response_treats_absent_or_false_is_error_as_success() {
        let body = "Title: A\nDescription: d\nURL: https://example.com/";
        assert_eq!(
            parse_response(&text_response(body), 5)
                .ok()
                .map(|h| h.len()),
            Some(1)
        );
        let explicit = json!({"isError": false, "content": [{"type": "text", "text": body}]});
        assert_eq!(parse_response(&explicit, 5).ok().map(|h| h.len()), Some(1));
    }

    #[test]
    fn parse_response_rejects_non_bool_is_error_as_malformed() {
        let response = json!({"isError": "true", "content": [{"type": "text", "text": "x"}]});
        assert!(matches!(
            parse_response(&response, 5),
            Err(BraveSearchError::Malformed)
        ));
    }

    #[test]
    fn parse_response_rejects_multiple_content_blocks_as_malformed() {
        let response = json!({"content": [
            {"type": "text", "text": "Title: A\nDescription: d\nURL: https://example.com/"},
            {"type": "text", "text": "Title: B\nDescription: d\nURL: https://example.com/b"}
        ]});
        assert!(matches!(
            parse_response(&response, 5),
            Err(BraveSearchError::Malformed)
        ));
    }

    #[test]
    fn parse_response_rejects_text_over_64_kib_as_malformed() {
        let prefix = "Title: A\nDescription: ";
        let suffix = "\nURL: https://example.com/";
        let at_limit = format!(
            "{prefix}{}{suffix}",
            "x".repeat(MAX_RESPONSE_BYTES - prefix.len() - suffix.len())
        );
        assert_eq!(at_limit.len(), MAX_RESPONSE_BYTES);
        let hits =
            parse_response(&text_response(&at_limit), 5).expect("text at the cap is accepted");
        assert_eq!(hits.len(), 1);

        let over = format!("{at_limit}x");
        assert!(matches!(
            parse_response(&text_response(&over), 5),
            Err(BraveSearchError::Malformed)
        ));
    }

    #[test]
    fn parse_response_takes_at_most_count_records() {
        let text = "Title: A\nDescription: a\nURL: https://example.com/a\n\n\
                    Title: B\nDescription: b\nURL: https://example.com/b\n\n\
                    Title: C\nDescription: c\nURL: https://example.com/c";
        let hits = parse_response(&text_response(text), 2).expect("valid records");
        assert_eq!(hits.len(), 2);
        assert!(hits[1].citation == hit_citation("https://example.com/b"));
        let all = parse_response(&text_response(text), 10).expect("valid records");
        assert_eq!(all.len(), 3);
    }

    #[test]
    fn parse_response_maps_brave_error_text_when_is_error_is_true() {
        let rate = json!({"isError": true, "content": [{"type": "text", "text": "Error: Rate limit exceeded"}]});
        assert!(matches!(
            parse_response(&rate, 5),
            Err(BraveSearchError::RateLimited)
        ));
        let unknown = json!({"isError": true, "content": [{"type": "text", "text": "boom"}]});
        assert!(matches!(
            parse_response(&unknown, 5),
            Err(BraveSearchError::Rejected)
        ));
        let no_text = json!({"isError": true, "content": []});
        assert!(matches!(
            parse_response(&no_text, 5),
            Err(BraveSearchError::Rejected)
        ));
    }

    #[test]
    fn classify_status_maps_rate_limit_server_and_other_codes() {
        assert!(matches!(
            classify_status(429),
            BraveSearchError::RateLimited
        ));
        assert!(matches!(
            classify_status(500),
            BraveSearchError::Unavailable
        ));
        assert!(matches!(
            classify_status(503),
            BraveSearchError::Unavailable
        ));
        assert!(matches!(
            classify_status(599),
            BraveSearchError::Unavailable
        ));
        assert!(matches!(classify_status(400), BraveSearchError::Rejected));
        assert!(matches!(classify_status(401), BraveSearchError::Rejected));
        assert!(matches!(classify_status(499), BraveSearchError::Rejected));
        assert!(matches!(classify_status(600), BraveSearchError::Rejected));
    }

    #[test]
    fn classify_brave_error_maps_documented_failures() {
        for text in ["Rate limit exceeded", "Error: Rate limit exceeded"] {
            assert!(matches!(
                classify_brave_error(text),
                BraveSearchError::RateLimited
            ));
        }
        for text in ["fetch failed", "Error: fetch failed"] {
            assert!(matches!(
                classify_brave_error(text),
                BraveSearchError::Unavailable
            ));
        }
        for text in [
            "Brave API error: 503 Service Unavailable",
            "Error: Brave API error: 503 Service Unavailable",
        ] {
            assert!(matches!(
                classify_brave_error(text),
                BraveSearchError::Unavailable
            ));
        }
        assert!(matches!(
            classify_brave_error("Error: Brave API error: 429 Too Many Requests"),
            BraveSearchError::RateLimited
        ));
    }

    #[test]
    fn classify_brave_error_rejects_unknown_text() {
        for text in [
            "Brave API error: 401 Unauthorized",
            "Error: invalid query",
            "something unexpected",
            "",
        ] {
            assert!(matches!(
                classify_brave_error(text),
                BraveSearchError::Rejected
            ));
        }
    }

    #[test]
    fn classify_mcp_error_maps_unavailable_and_malformed_errors() {
        let unavailable = anyhow::Error::new(McpUnavailable("server gone".to_string()));
        assert!(matches!(
            classify_mcp_error(&unavailable),
            BraveSearchError::Unavailable
        ));

        let decode = serde_json::from_str::<Value>("{").expect_err("invalid JSON");
        assert!(matches!(
            classify_mcp_error(&anyhow::Error::new(decode)),
            BraveSearchError::Malformed
        ));
    }

    #[test]
    fn classify_mcp_error_uses_rpc_data_http_status_before_message() {
        let rpc = |message: &str, data: Option<Value>| {
            anyhow::Error::new(RpcError {
                code: -32603,
                message: message.to_string(),
                data,
            })
        };
        // data.http_status wins over the message text.
        assert!(matches!(
            classify_mcp_error(&rpc(
                "Brave API error: 503",
                Some(json!({"http_status": 429}))
            )),
            BraveSearchError::RateLimited
        ));
        assert!(matches!(
            classify_mcp_error(&rpc("anything", Some(json!({"http_status": 503})))),
            BraveSearchError::Unavailable
        ));
        assert!(matches!(
            classify_mcp_error(&rpc("anything", Some(json!({"http_status": 401})))),
            BraveSearchError::Rejected
        ));
        // Without data.http_status the message is classified.
        assert!(matches!(
            classify_mcp_error(&rpc("Brave API error: 503 Service Unavailable", None)),
            BraveSearchError::Unavailable
        ));
        assert!(matches!(
            classify_mcp_error(&rpc("Error: Rate limit exceeded", Some(json!({})))),
            BraveSearchError::RateLimited
        ));
        assert!(matches!(
            classify_mcp_error(&rpc("unknown failure", None)),
            BraveSearchError::Rejected
        ));
    }

    #[test]
    fn classify_mcp_error_rejects_other_errors() {
        assert!(matches!(
            classify_mcp_error(&anyhow!("plain failure")),
            BraveSearchError::Rejected
        ));
    }
}
