//! The delete guard on systems without one: it reports `unsupported` and
//! leaves the bash tool unchanged.

use std::path::Path;
use std::sync::Arc;

use tokio::process::Command;

use super::{GuardConfig, GuardState, GuardStatus};
use crate::jobs::Folder;
use crate::types::AgentToolResult;

#[derive(Debug)]
pub struct DeleteGuard;

impl DeleteGuard {
    pub fn new(_config: GuardConfig) -> Arc<Self> {
        Arc::new(Self)
    }

    pub fn start(self: &Arc<Self>) {}

    pub fn status(&self) -> GuardStatus {
        GuardStatus {
            state: GuardState::Unsupported,
            reason: Some("the delete guard does not run on this system".to_owned()),
            refusals_since_start: 0,
            last_refusal_at: None,
        }
    }

    pub(in crate::tools) async fn begin(
        self: &Arc<Self>,
        _folder: Option<&Path>,
        _session: Option<&str>,
        _tool_call: &str,
    ) -> Result<Option<Launch>, String> {
        Ok(None)
    }
}

pub(crate) fn refused_to(_job: &Folder) -> Vec<String> {
    Vec::new()
}

/// Never created here.
pub(in crate::tools) enum Launch {}

impl Launch {
    pub(in crate::tools) fn apply(&self, _command: &mut Command) {
        match *self {}
    }

    pub(in crate::tools) fn started(&self, _group: Option<u32>) {
        match *self {}
    }

    pub(in crate::tools) fn follow(&self, _job: &Folder) {
        match *self {}
    }

    pub(in crate::tools) fn search_path(&self, _path: &str) -> String {
        match *self {}
    }

    pub(in crate::tools) fn finish(
        self,
        _result: Result<AgentToolResult, String>,
    ) -> Result<AgentToolResult, String> {
        match self {}
    }
}
