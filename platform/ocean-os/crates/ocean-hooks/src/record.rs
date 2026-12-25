//! What is kept and shown of a run. Whoever may follow a chat reads this, so it has
//! no command, no argument and nothing that the program printed.

use std::{fmt, process::ExitStatus};

use serde::{Deserialize, Serialize};

use crate::HookEvent;

/// What came of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunResult {
    /// It had no objection, or nobody waited for its answer.
    Passed,
    /// A person has to decide.
    Asked,
    /// The action did not happen. For `Stop`, the model had to go on.
    Blocked,
    /// It gave no answer, and the action went on.
    Failed,
}

impl RunResult {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Asked => "asked",
            Self::Blocked => "blocked",
            Self::Failed => "failed",
        }
    }
}

/// One run of a hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookRun {
    /// Its `name`, or its event and place such as `Stop#1`.
    pub hook: String,
    pub event: HookEvent,
    /// What `match` was compared with, such as the name of the tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub result: RunResult,
    /// Why it failed. With `on_failure = "block"` the result is still `blocked`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    /// What it asked for and Ocean does not do.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignored: Vec<String>,
    pub took_ms: u64,
}

impl HookRun {
    /// The line that a chat shows about a hook that stopped something or failed.
    pub fn notice(&self) -> Option<String> {
        let Self { hook, event, .. } = self;
        let failure = self.failure.as_deref();
        if self.result == RunResult::Failed {
            let failure = failure.unwrap_or("it gave no answer");
            let event = event.as_str();
            return Some(format!("Hook `{hook}` for {event} failed: {failure}"));
        }
        if self.result != RunResult::Blocked {
            return None;
        }
        let why = failure.map_or_else(String::new, |failure| format!(": {failure}"));
        let did = match event {
            HookEvent::Stop => "asked the model to go on",
            HookEvent::UserPromptSubmit => "stopped this message",
            HookEvent::PreCompact => "stopped the summary",
            _ => {
                let what = self.subject.as_deref().unwrap_or("this");
                return Some(format!("Hook `{hook}` stopped {what}{why}"));
            }
        };
        Some(format!("Hook `{hook}` {did}{why}"))
    }
}

/// Why a hook gave no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// For everybody.
    pub what: String,
    /// What the system or the program said about it, for the owner alone.
    details: String,
}

impl Failure {
    pub(crate) fn new(what: impl Into<String>, details: impl ToString) -> Self {
        Self {
            what: what.into(),
            details: details.to_string(),
        }
    }

    pub(crate) fn exited(status: ExitStatus, stderr: &str) -> Self {
        let what = match status.code() {
            Some(code) => format!("it exited with status {code}"),
            None => format!("it was ended by a {status}"),
        };
        Self::new(what, stderr)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.what)?;
        if !self.details.is_empty() {
            write!(f, ": {}", self.details)?;
        }
        Ok(())
    }
}
