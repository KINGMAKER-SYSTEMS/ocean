use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use ocean_mcp::provider::{BraveSearchError, McpProvider};
use ocean_runtime::capability::{CapabilityProvider, SessionContext, SharedTool};
use ocean_runtime::types::{AgentTool, AgentToolResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::time::{Duration, Instant};

use crate::config::{SearchAdapter, SearchProviderConfig, WebSearchConfig};

const MAX_QUERY_BYTES: usize = 400;
const MAX_QUERY_WORDS: usize = 50;
const MAX_RESULTS: usize = 10;
const DEFAULT_RESULTS: usize = 5;
const MAX_OUTPUT_BYTES: usize = 16 * 1024;
const SEARCH_BUDGET: Duration = Duration::from_secs(12);
const ATTEMPT_BUDGET: Duration = Duration::from_secs(5);

pub(crate) struct WebSearchProvider(Arc<WebSearchTool>);

impl WebSearchProvider {
    pub fn new(config: WebSearchConfig, mut servers: HashMap<String, Arc<McpProvider>>) -> Self {
        let recipients = config
            .providers
            .iter()
            .map(|provider| {
                let adapter = match provider.adapter {
                    SearchAdapter::BraveMcp => "Brave MCP",
                };
                format!("{} ({adapter} server {})", provider.name, provider.server)
            })
            .collect::<Vec<_>>()
            .join(" → ");
        let description = format!(
            "Search the public web. With permission, sends the query to these configured recipients in fallback order: {recipients}. Advances only on outage, rate limit, or a malformed response. Returns the serving provider and cited results."
        );
        let targets = config
            .providers
            .into_iter()
            .map(|config| SearchTarget {
                server: servers.remove(&config.server),
                config,
            })
            .collect();
        Self(Arc::new(WebSearchTool {
            description,
            targets,
        }))
    }
}

#[async_trait]
impl CapabilityProvider for WebSearchProvider {
    fn id(&self) -> &str {
        "web_search"
    }

    async fn tools(&self, _: &SessionContext) -> Vec<SharedTool> {
        vec![self.0.clone()]
    }
}

struct SearchTarget {
    config: SearchProviderConfig,
    server: Option<Arc<McpProvider>>,
}

struct WebSearchTool {
    description: String,
    targets: Vec<SearchTarget>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    query: String,
    count: Option<usize>,
}

#[derive(Serialize)]
struct SearchOutput<'a, Hit> {
    provider: &'a str,
    results: Vec<Hit>,
}

#[async_trait]
impl AgentTool for WebSearchTool {
    fn name(&self) -> &str {
        "web_search"
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn writes_files(&self) -> bool {
        false
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "minLength": 1, "maxLength": MAX_QUERY_BYTES,
                          "description": "Search query, at most 400 UTF-8 bytes and 50 words"},
                "count": {"type": "integer", "minimum": 1, "maximum": MAX_RESULTS, "default": DEFAULT_RESULTS}
            },
            "required": ["query"],
            "additionalProperties": false
        })
    }

    fn requires_permission(&self) -> bool {
        true
    }

    async fn execute(&self, _: &str, args: Value) -> Result<AgentToolResult, String> {
        let SearchArgs { query, count } =
            serde_json::from_value(args).map_err(|_| "invalid web_search arguments")?;
        let count = count.unwrap_or(DEFAULT_RESULTS);
        if query.len() > MAX_QUERY_BYTES
            || query.trim().is_empty()
            || query.split_whitespace().count() > MAX_QUERY_WORDS
            || !(1..=MAX_RESULTS).contains(&count)
        {
            return Err("web_search query or result count is outside its limits".into());
        }
        let query = query.trim();

        let deadline = Instant::now() + SEARCH_BUDGET;
        let mut failures = Vec::new();
        for target in &self.targets {
            let now = Instant::now();
            if now >= deadline {
                return Err("web_search deadline exceeded".into());
            }
            let attempt_deadline = deadline.min(now + ATTEMPT_BUDGET);
            let outcome = match (&target.server, target.config.adapter) {
                (Some(server), SearchAdapter::BraveMcp) => {
                    server
                        .brave_web_search(query, count, attempt_deadline)
                        .await
                }
                (None, _) => Err(BraveSearchError::Rejected),
            };
            let name = &target.config.name;
            let reason = match outcome {
                Ok(results) => {
                    return bounded_output(SearchOutput {
                        provider: name,
                        results,
                    })
                }
                Err(BraveSearchError::Unavailable) => "unavailable",
                Err(BraveSearchError::RateLimited) => "rate limited",
                Err(BraveSearchError::Malformed) => "malformed response",
                Err(BraveSearchError::Rejected) => {
                    return Err(format!("web_search rejected by {name}"))
                }
            };
            failures.push(format!("{name} ({reason})"));
        }
        Err(format!(
            "web_search providers exhausted: {}",
            failures.join(", ")
        ))
    }
}

fn bounded_output(mut output: SearchOutput<'_, impl Serialize>) -> Result<AgentToolResult, String> {
    loop {
        let text =
            serde_json::to_string(&output).map_err(|_| "could not encode web_search results")?;
        if text.len() <= MAX_OUTPUT_BYTES {
            return Ok(AgentToolResult::text(text));
        }
        if output.results.pop().is_none() {
            return Err("web_search result exceeds the output limit".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_protocol::Content;

    fn result_text(result: &AgentToolResult) -> &str {
        let [Content::Text { text, .. }] = result.content.as_slice() else {
            panic!("expected a single text block");
        };
        text
    }

    #[test]
    fn bounded_output_returns_under_cap_json_unchanged() {
        let output = SearchOutput {
            provider: "fixture",
            results: vec!["first", "second"],
        };
        let expected = serde_json::to_string(&output).unwrap();
        assert!(expected.len() < MAX_OUTPUT_BYTES);

        let result = bounded_output(output).unwrap();

        assert_eq!(result_text(&result), expected);
    }

    #[test]
    fn bounded_output_drops_trailing_results_until_json_fits() {
        // Each trailing hit exceeds the byte cap even though its character count does not.
        let oversized = "é".repeat(MAX_OUTPUT_BYTES / 2);
        let output = SearchOutput {
            provider: "fixture",
            results: vec!["first", "second", &oversized, &oversized],
        };
        let result = bounded_output(output).unwrap();
        let text = result_text(&result);

        assert!(text.len() <= MAX_OUTPUT_BYTES);
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap(),
            json!({"provider": "fixture", "results": ["first", "second"]})
        );
    }

    #[test]
    fn bounded_output_errors_when_empty_results_still_exceed_cap() {
        // The output contains the provider name, not the original query.
        let provider = "p".repeat(MAX_OUTPUT_BYTES);
        let output = SearchOutput::<&str> {
            provider: &provider,
            results: vec![],
        };

        assert_eq!(
            bounded_output(output).unwrap_err(),
            "web_search result exceeds the output limit"
        );
    }
}
