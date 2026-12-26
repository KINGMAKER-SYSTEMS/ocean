//! `jobs` shows and stops what a chat has in the background: commands and waits.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::jobs::JobHost;
use crate::types::{AgentTool, AgentToolResult, Concurrency};

pub struct JobsTool(Arc<dyn JobHost>);

impl JobsTool {
    pub fn new(host: Arc<dyn JobHost>) -> Self {
        Self(host)
    }
}

#[async_trait]
impl AgentTool for JobsTool {
    fn name(&self) -> &str {
        "jobs"
    }
    fn description(&self) -> &str {
        "The commands and waits of this chat in the background. `list` shows them, and `stop` ends one and returns what it printed. You need not ask for results: they come to you by themselves."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["list", "stop"]},
                "job": {"type": "integer", "description": "The number of the job to stop."}
            },
            "required": ["action"]
        })
    }
    fn concurrency_for(&self, args: &Value) -> Concurrency {
        match args["action"].as_str() {
            Some("list") => Concurrency::Shared,
            _ => Concurrency::Exclusive,
        }
    }
    /// What a job wrote is not the work of the call that stops it.
    fn writes_files(&self) -> bool {
        false
    }
    async fn execute(&self, id: &str, args: Value) -> Result<AgentToolResult, String> {
        let text = match args["action"].as_str() {
            Some("list") => self.0.list().await,
            Some("stop") => {
                let job = args["job"].as_i64().ok_or("missing 'job'")?;
                self.0.stop(id, job).await
            }
            _ => Err("'action' must be 'list' or 'stop'".into()),
        };
        text.map(AgentToolResult::text)
    }
}
