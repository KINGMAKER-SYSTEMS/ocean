//! One tool of an MCP server, as the agent sees it: named
//! `mcp__<server>__<tool>`, so that it can collide neither with a built-in tool
//! nor with another server's.

use std::sync::Arc;

use async_trait::async_trait;
use ocean_runtime::capability::SharedTool;
use ocean_runtime::types::{default_tool_timeout, AgentTool, AgentToolResult};
use serde_json::{json, Value};
use tokio::sync::watch;
use tokio::time::{Duration, Instant};

use crate::client::{bounded_error, McpClient, McpToolDef};
use crate::servers::{send, State, ToolList};

/// What a server said about one of its tools. It outlives the connection: a
/// server that is down keeps its tools.
#[derive(Clone, PartialEq)]
pub(crate) struct ToolSpec {
    server: String,
    name: String,
    pub(crate) remote_name: String,
    description: String,
    parameters: Value,
    /// The server's `timeout_secs`, if it has one.
    limit: Option<Duration>,
}

impl ToolSpec {
    pub(crate) fn with_limit(&self, limit: Option<Duration>) -> Self {
        Self {
            limit,
            ..self.clone()
        }
    }
}

/// The server and the server's own name of the tool `mcp__<server>__<tool>`.
pub(crate) fn split_name(name: &str) -> Option<(&str, &str)> {
    name.strip_prefix("mcp__")?.split_once("__")
}

/// The tools of one server, sorted by name. A server may list them in another
/// order after a restart, and the order is part of the cached prompt.
pub(crate) fn specs(server: &str, defs: Vec<McpToolDef>, limit: Option<Duration>) -> ToolList {
    let mut specs: Vec<_> = defs
        .into_iter()
        .map(|def| {
            Arc::new(ToolSpec {
                server: server.to_string(),
                name: format!("mcp__{server}__{}", def.name),
                remote_name: def.name,
                description: def.description.unwrap_or_else(|| "MCP tool".to_string()),
                parameters: normalize_schema(def.input_schema),
                limit,
            })
        })
        .collect();
    specs.sort_by(|a, b| a.name.cmp(&b.name));
    Arc::new(specs)
}

/// The tools a server offers now, each bound to the server and not to its
/// present connection.
pub(crate) fn tools(server: &watch::Receiver<State>) -> Vec<SharedTool> {
    let state = server.borrow();
    let tools = state.tools().iter();
    tools
        .map(|spec| {
            Arc::new(McpTool {
                spec: spec.clone(),
                server: server.clone(),
            }) as SharedTool
        })
        .collect()
}

struct McpTool {
    spec: Arc<ToolSpec>,
    server: watch::Receiver<State>,
}

/// How much later than the call itself the agent loop gives up, so that the
/// call can say what happened.
const TIMEOUT_GRACE: Duration = Duration::from_secs(5);

impl McpTool {
    fn limit(&self) -> Duration {
        self.spec.limit.unwrap_or_else(default_tool_timeout)
    }
}

#[async_trait]
impl AgentTool for McpTool {
    fn name(&self) -> &str {
        &self.spec.name
    }

    fn description(&self) -> &str {
        &self.spec.description
    }

    fn parameters(&self) -> Value {
        self.spec.parameters.clone()
    }

    /// MCP tools mutate external systems; require permission by default, same as
    /// `bash`/`write`/`edit`.
    fn requires_permission(&self) -> bool {
        true
    }

    fn execute_timeout(&self, _args: &Value) -> Duration {
        self.limit().saturating_add(TIMEOUT_GRACE)
    }

    /// Runs once, on the connection there is now. A connection that ends during
    /// the call ends the call: the server may have done its work already.
    async fn execute(&self, _tool_call_id: &str, args: Value) -> Result<AgentToolResult, String> {
        let (server, name) = (&self.spec.server, &self.spec.remote_name);
        let client = self.server.borrow().client(server)?;
        let deadline = Instant::now() + self.limit();
        let call = |client: Arc<McpClient>| {
            let args = args.clone();
            async move { client.call_tool(name, args, deadline).await }
        };
        match send(&self.server, server, client, deadline, call).await {
            Ok(res) if res.is_error => {
                // Tool-execution error: surface as an error tool result so the
                // model can react, not as a hard failure.
                let mut text = res.text();
                if text.is_empty() {
                    text = format!("MCP tool `{name}` reported an error");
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
        json!({ "type": "object" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_order_of_the_same_tools_is_no_change() {
        let listed = |names: [&str; 3]| {
            let defs = names.map(|name| McpToolDef {
                name: name.into(),
                description: None,
                input_schema: Value::Null,
            });
            let specs = specs("srv", defs.into(), None);
            specs.iter().map(|s| s.name.clone()).collect::<Vec<_>>()
        };
        assert_eq!(listed(["b", "c", "a"]), listed(["c", "a", "b"]));
    }

    // An object schema is the one valid shape: it must pass through unchanged
    // (properties, required, and any other keys included), byte-for-byte.
    #[test]
    fn normalize_schema_returns_object_schema_unchanged() {
        let schema = json!({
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
        assert_eq!(normalize_schema(json!({})), json!({}));
    }

    // Every non-object shape (null when the server omitted inputSchema, array,
    // string, number, bool) degrades to the permissive `{"type":"object"}`.
    #[test]
    fn normalize_schema_defaults_non_objects_to_object() {
        for schema in [
            Value::Null,
            json!(["a", "b"]),
            json!("object"),
            json!(42),
            json!(1.5),
            json!(true),
            json!(false),
        ] {
            assert_eq!(normalize_schema(schema), json!({ "type": "object" }));
        }
    }
}
