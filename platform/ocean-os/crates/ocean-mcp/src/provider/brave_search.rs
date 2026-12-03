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
