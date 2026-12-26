//! `wait_for` waits for a job, a line, a file or a time, so that no agent has to ask again
//! and again.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::jobs::{wait::HOLDS, JobHost, Wait};
use crate::types::{AgentTool, AgentToolResult};

/// How long a call may take that holds its turn.
pub(crate) const LONGEST_CALL: Duration = HOLDS.saturating_add(Duration::from_secs(60));

pub struct WaitForTool {
    host: Arc<dyn JobHost>,
    cwd: PathBuf,
}

impl WaitForTool {
    pub fn new(host: Arc<dyn JobHost>, cwd: PathBuf) -> Self {
        Self { host, cwd }
    }
}

/// It reads what `read` reads, and asks for as little.
#[async_trait]
impl AgentTool for WaitForTool {
    fn name(&self) -> &str {
        "wait_for"
    }
    fn description(&self) -> &str {
        match self.host.goes_on_by_itself() {
            true => {
                "Wait instead of asking again and again. What has already happened is returned at once. Otherwise your turn ends here, and a new one starts when it happens or the limit is over."
            }
            false => {
                "Wait instead of asking again and again. Returns when it has happened, or after 10 minutes at the latest."
            }
        }
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "what": {"type": "string", "enum": ["job", "line", "file", "time"], "description": "job: it ends. line: a file or the output of a job has a line that matches. file: it exists. time: limit_secs are over."},
                "target": {"type": "string", "description": "Path or job number."},
                "pattern": {"type": "string", "description": "Regular expression for line."},
                "limit_secs": {"type": "integer", "description": "Default 3600, at most 604800."}
            },
            "required": ["what"]
        })
    }
    fn writes_files(&self) -> bool {
        false
    }
    fn execute_timeout(&self, _: &Value) -> Duration {
        LONGEST_CALL
    }
    async fn execute(&self, id: &str, args: Value) -> Result<AgentToolResult, String> {
        let wait = Wait::parse(&args, &self.cwd)?;
        self.host.wait_for(id, wait, &self.cwd).await
    }
}
