//! Adapters are fail-closed until a confined worker environment is provided.
use crate::dispatch::{RunOutcome, RunResult};
use anyhow::Result;
use std::path::Path;

#[derive(Debug, Clone, Copy)]
pub enum CliHarness {
    Claude,
    Codex,
}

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
