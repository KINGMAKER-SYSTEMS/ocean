//! What a helper may do: read.
//!
//! A helper is a session that works on a task of another one, while no person follows
//! it. Whether it may also change files is still to be decided. Until then this is the
//! one place that says what it may use, and [`only`] holds every turn of it to that.

use std::{path::PathBuf, sync::Arc};

use async_trait::async_trait;
use serde_json::Value;

use crate::capability::SharedTool;
use crate::progress::ToolProgress;
use crate::tools::bash;
use crate::types::{AgentTool, AgentToolResult, Concurrency, ToolExecutionResult};

/// The tools that a helper can have: none that writes a file, sends something out,
/// changes a machine or starts a program of its own. A request for a page on the web
/// sends something out as well. `recall` looks into the saved notes; what saves or
/// changes one would let a helper write what other chats go by. The sessions that the
/// last ones reach are helpers too, or the sender of the task.
pub const TOOLS: &[&str] = &[
    "read",
    "ls",
    "glob",
    "grep",
    "ast_grep",
    "recall",
    SHELL,
    "session_send",
    "session_list",
    "session_cancel",
    ASK,
];

/// Among them, the shell. It runs only the commands on Ocean's list of readers.
pub const SHELL: &str = "bash";

/// The tool with which it asks whoever gave it the task. Only its own agent has to list it.
pub const ASK: &str = "session_ask";

/// The same for the models that send helpers and that are some.
pub const RULE: &str = "A helper only reads: it has no tool that changes a file, sends something \
    out or uses the web, and its shell, if it has one, runs only commands that read, such as cat, \
    rg, find and git log, show or diff.";

/// Leave a helper what it may have.
pub fn only(tools: Vec<SharedTool>) -> Vec<SharedTool> {
    let allowed = tools
        .into_iter()
        .filter(|tool| TOOLS.contains(&tool.name()));
    allowed
        .map(|tool| match tool.name() {
            SHELL => Arc::new(ReadingShell::new(tool)) as SharedTool,
            _ => tool,
        })
        .collect()
}

/// The shell of a helper. Everything else about it stays, also that it asks.
struct ReadingShell {
    shell: SharedTool,
    description: String,
}

impl ReadingShell {
    fn new(shell: SharedTool) -> Self {
        let description = format!(
            "{} Here every command must be one that only reads, such as cat, ls, rg, grep, find, \
             head, tail, wc and git log, show, diff, status or blame, alone or in a pipe. Any \
             other is refused.",
            shell.description()
        );
        Self { shell, description }
    }

    fn check(args: &Value) -> Result<(), String> {
        if bash::only_reads(args) {
            return Ok(());
        }
        Err(
            "refused: a helper may only run commands that read, and this one is not known to be \
             one. Use another command or say in your answer what is left to do."
                .into(),
        )
    }
}

#[async_trait]
impl AgentTool for ReadingShell {
    fn places(&self, args: &Value) -> Vec<PathBuf> {
        self.shell.places(args)
    }
    fn name(&self) -> &str {
        self.shell.name()
    }
    fn label(&self) -> &str {
        self.shell.label()
    }
    fn description(&self) -> &str {
        &self.description
    }
    fn parameters(&self) -> Value {
        self.shell.parameters()
    }
    fn requires_permission(&self) -> bool {
        self.shell.requires_permission()
    }
    fn explicit_permission_preview(&self, args: &Value) -> Result<Option<Value>, String> {
        self.shell.explicit_permission_preview(args)
    }
    fn concurrency_for(&self, args: &Value) -> Concurrency {
        self.shell.concurrency_for(args)
    }
    fn writes_files(&self) -> bool {
        false
    }
    fn execute_timeout(&self, args: &Value) -> std::time::Duration {
        self.shell.execute_timeout(args)
    }
    async fn execute(&self, id: &str, args: Value) -> Result<AgentToolResult, String> {
        Self::check(&args)?;
        self.shell.execute(id, args).await
    }
    async fn execute_for_run(&self, id: &str, args: Value) -> Result<ToolExecutionResult, String> {
        Self::check(&args)?;
        self.shell.execute_for_run(id, args).await
    }
    async fn execute_reporting(
        &self,
        id: &str,
        args: Value,
        progress: ToolProgress,
    ) -> Result<ToolExecutionResult, String> {
        Self::check(&args)?;
        self.shell.execute_reporting(id, args, progress).await
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::tools::default_tools;

    #[test]
    fn a_helper_has_no_tool_that_changes_something() {
        let left = only(default_tools());
        let mut names: Vec<_> = left.iter().map(|tool| tool.name()).collect();
        names.sort_unstable();
        assert_eq!(names, ["bash", "glob", "grep", "ls", "read"]);
        for tool in &left {
            assert!(!tool.writes_files(), "{}", tool.name());
            let asks = tool.requires_permission();
            assert_eq!(asks, tool.name() == SHELL, "{}", tool.name());
        }
    }

    #[tokio::test]
    async fn the_shell_of_a_helper_runs_readers_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), "one\ntwo\n").unwrap();
        let shell = Arc::new(bash::BashTool::for_cwd(dir.path().into()));
        let [shell] = &only(vec![shell])[..] else {
            panic!("the shell stays");
        };
        let written = &dir.path().join("b");
        let run = |command: &str| {
            let args = json!({ "command": command });
            async move {
                let direct = shell.execute("1", args.clone()).await;
                let for_run = shell.execute_for_run("2", args.clone()).await;
                let progress = ToolProgress::default();
                let reported = shell.execute_reporting("3", args, progress).await;
                [
                    direct.is_ok(),
                    for_run.is_ok(),
                    reported.is_ok(),
                    written.exists(),
                ]
            }
        };
        for command in ["touch b", "cat a > b", "cat a; cp a b", "$(cp a b)", "make"] {
            assert_eq!(run(command).await, [false; 4], "{command}");
        }
        if cfg!(unix) {
            assert_eq!(run("cat a | wc -l").await, [true, true, true, false]);
        }
        assert!(shell.description().contains("only reads"));
    }
}
