//! `wait_for` waits for whatever a chat can wait for ([`What`]), so that no agent has to
//! ask again and again.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::jobs::{wait::HOLDS, JobHost, Wait, What};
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

/// It reads files as `read` does, which asks for nothing.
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
        let waits = self.host.waits().iter().map(|what| what.words());
        let (names, meanings): (Vec<_>, Vec<_>) = waits
            .map(|(name, meaning)| (name, format!("{name}: {meaning}.")))
            .unzip();
        json!({
            "type": "object",
            "properties": {
                "what": {"type": "string", "enum": names, "description": meanings.join(" ")},
                "target": {"type": "string", "description": "Path, job number, address, or commit: one of this folder (default HEAD) or owner/repo@hash."},
                "pattern": {"type": "string", "description": "Regular expression for line or url."},
                "limit_secs": {"type": "integer", "description": "Default 3600, at most 604800."}
            },
            "required": ["what"]
        })
    }
    /// Only rooms offer `web_fetch`, and they have no waits. So whoever can wait for an
    /// address could reach it only with a tool that asks. GitHub is asked with the login
    /// that the owner gave to `gh`.
    fn permission_for(&self, args: &Value) -> Option<String> {
        let what = What::deserialize(&args["what"]).ok();
        let asked = match what.filter(|what| self.host.waits().contains(what))? {
            What::Url => "wait_for url",
            What::Checks => "wait_for checks",
            What::Job | What::Line | What::File | What::Time => return None,
        };
        Some(asked.into())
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
