//! Fixed external-harness protocols. A production confined worker is still
//! required before either CLI can execute; the daemon never supplies one yet.
use crate::dispatch::{RunOutcome, RunResult};
use anyhow::{bail, Result};
use async_trait::async_trait;
use std::{fs::File, path::Path};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliHarness {
    Claude,
    Codex,
}

/// A fixed invocation, not a caller-supplied executable or shell command.
#[derive(Debug, PartialEq, Eq)]
pub struct CliInvocation {
    pub kind: CliHarness,
    pub args: Vec<String>,
    pub input: String,
}

/// The distinction between no process started and an unknown launched process
/// matters: an unknown outcome must keep its claim and must not be retried.
pub enum ConfinedExit {
    NotStarted,
    Exited { success: bool, stdout: String },
    Uncertain,
}

/// Implementations must start only the trusted executable named by `kind`, use
/// the open directory as cwd without reopening its pathname, and isolate the
/// worker from daemon/host credentials and unrelated files. They must keep Git
/// push/credentials unavailable to the worker. Merely clearing env is not an
/// implementation of this contract. No production implementation exists yet.
#[async_trait]
pub trait ConfinedRunner: Send + Sync {
    async fn run(&self, checkout: &File, invocation: &CliInvocation) -> ConfinedExit;
}

const RULES: &str =
    "Work only in the provided checkout. Do not push, open pull requests, or merge.";

fn invocation(kind: CliHarness, prompt: &str) -> CliInvocation {
    let args: &[&str] = match kind {
        CliHarness::Claude => &[
            "-p",
            "--setting-sources",
            "",
            "--settings",
            "{\"disableAllHooks\":true}",
            "--strict-mcp-config",
            "--permission-mode",
            "auto",
            "--model",
            "sonnet",
            "--output-format",
            "json",
            "--append-system-prompt",
            RULES,
        ],
        CliHarness::Codex => &[
            "exec",
            "--json",
            "--sandbox",
            "workspace-write",
            "--skip-git-repo-check",
            "--color",
            "never",
            "-",
        ],
    };
    CliInvocation {
        kind,
        args: args.iter().map(|s| (*s).to_owned()).collect(),
        input: prompt.to_owned(),
    }
}

/// Invoke a verified confined runner with the descriptor for a per-job clone.
/// A launched-but-unconfirmed worker returns an error, preserving the claim.
pub async fn run_confined_cli(
    runner: &dyn ConfinedRunner,
    kind: CliHarness,
    checkout: &File,
    prompt: &str,
) -> Result<RunResult> {
    if prompt.trim().is_empty() || prompt.len() > 65_536 {
        bail!("invalid factory prompt");
    }
    let run = invocation(kind, prompt);
    match runner.run(checkout, &run).await {
        ConfinedExit::NotStarted => Ok(RunResult {
            outcome: RunOutcome::Unavailable,
            summary: "confined worker unavailable".into(),
        }),
        ConfinedExit::Uncertain => bail!("worker execution outcome is uncertain"),
        ConfinedExit::Exited { success, stdout } => {
            // Never treat malformed or empty agent output as a successful run.
            let summary = match kind {
                CliHarness::Claude => stdout
                    .lines()
                    .rev()
                    .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                    .find_map(|value| {
                        if value.get("is_error").and_then(|v| v.as_bool()) != Some(false) {
                            return None;
                        }
                        value
                            .get("result")
                            .and_then(|v| v.as_str())
                            .map(str::to_owned)
                    }),
                CliHarness::Codex => stdout
                    .lines()
                    .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                    .filter_map(|value| {
                        if value.get("type").and_then(|v| v.as_str()) != Some("item.completed")
                            || value.pointer("/item/type").and_then(|v| v.as_str())
                                != Some("agent_message")
                        {
                            return None;
                        }
                        value
                            .pointer("/item/text")
                            .and_then(|v| v.as_str())
                            .map(str::to_owned)
                    })
                    .last(),
            };
            let summary = summary.filter(|s| !s.trim().is_empty());
            Ok(match (success, summary) {
                (true, Some(summary)) => RunResult {
                    outcome: RunOutcome::Done,
                    summary: summary.chars().take(4000).collect(),
                },
                _ => RunResult {
                    outcome: RunOutcome::Failed,
                    summary: "worker did not produce a successful final message".into(),
                },
            })
        }
    }
}

/// The legacy pathname API cannot establish checkout identity or isolation.
pub async fn run_cli(_kind: CliHarness, _checkout: &Path, _prompt: &str) -> Result<RunResult> {
    unavailable()
}
pub async fn run_cursor_sdk(_checkout: &Path, _prompt: &str) -> Result<RunResult> {
    unavailable()
}
fn unavailable() -> Result<RunResult> {
    Ok(RunResult {
        outcome: RunOutcome::Unavailable,
        summary: "worker confinement is not configured".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Runner {
        expected: CliHarness,
        exit: std::sync::Mutex<Option<ConfinedExit>>,
    }
    #[async_trait]
    impl ConfinedRunner for Runner {
        async fn run(&self, checkout: &File, invocation: &CliInvocation) -> ConfinedExit {
            assert!(checkout.metadata().unwrap().is_dir());
            assert_eq!(invocation.kind, self.expected);
            assert_eq!(invocation.input, "fix it");
            assert!(!invocation
                .args
                .iter()
                .any(|arg| arg.contains("dangerously") || arg == "--yolo" || arg == "--full-auto"));
            if self.expected == CliHarness::Codex {
                assert!(invocation
                    .args
                    .windows(2)
                    .any(|pair| pair == ["--sandbox", "workspace-write"]));
            }
            self.exit.lock().unwrap().take().unwrap()
        }
    }
    fn fixture(kind: CliHarness, exit: ConfinedExit) -> (File, Runner) {
        let dir = tempfile::tempdir().unwrap();
        (
            File::open(dir.path()).unwrap(),
            Runner {
                expected: kind,
                exit: std::sync::Mutex::new(Some(exit)),
            },
        )
    }
    #[tokio::test]
    async fn fixed_cli_protocols_require_a_successful_final_message() {
        for (kind, stdout) in [
            (CliHarness::Claude, "{\"is_error\":false,\"result\":\"complete\"}"),
            (CliHarness::Codex, "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"complete\"}}"),
        ] {
            let (checkout, runner) = fixture(kind, ConfinedExit::Exited { success: true, stdout: stdout.into() });
            let result = run_confined_cli(&runner, kind, &checkout, "fix it").await.unwrap();
            assert_eq!(result.outcome, RunOutcome::Done);
            assert_eq!(result.summary, "complete");
            let (checkout, runner) = fixture(kind, ConfinedExit::Exited { success: true, stdout: "not a result".into() });
            assert_eq!(run_confined_cli(&runner, kind, &checkout, "fix it").await.unwrap().outcome, RunOutcome::Failed);
        }
    }
    #[tokio::test]
    async fn no_start_releases_but_uncertain_never_retries() {
        let (checkout, runner) = fixture(CliHarness::Codex, ConfinedExit::NotStarted);
        assert_eq!(
            run_confined_cli(&runner, CliHarness::Codex, &checkout, "fix it")
                .await
                .unwrap()
                .outcome,
            RunOutcome::Unavailable
        );
        let (checkout, runner) = fixture(CliHarness::Claude, ConfinedExit::Uncertain);
        assert!(
            run_confined_cli(&runner, CliHarness::Claude, &checkout, "fix it")
                .await
                .is_err()
        );
    }
}
