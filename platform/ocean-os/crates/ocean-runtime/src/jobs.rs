//! Commands that outlive their call, their turn and Ocean itself.
//!
//! A command of a bound session runs under a small program of its own, the
//! runner ([`runner`]), and leaves everything in one [`Folder`]. So any Ocean can
//! read it, wait for it and stop it, whichever one started it. What is saved about
//! a job, and which chat it belongs to, is the business of a [`JobHost`], which the
//! daemon has.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use async_trait::async_trait;
use ocean_protocol::Message;
use tokio_util::sync::CancellationToken;

pub mod folder;
#[cfg(unix)]
pub mod runner;
pub mod text;

pub use folder::{End, Folder, How, Runner, Stream};

/// How long a job may run that has no time limit of its own.
pub const LONGEST: Duration = Duration::from_secs(6 * 60 * 60);

/// The jobs of one turn.
#[async_trait]
pub trait JobHost: Send + Sync {
    /// Whether the turn has jobs at all. If not, it only hears of what else its chat
    /// waited for.
    fn are_there(&self) -> bool {
        true
    }

    /// Whether the commands of this turn are jobs. If not, the turn only hears of those
    /// that its chat has.
    fn runs_commands(&self) -> bool {
        true
    }

    /// Save that `call` starts this command in `cwd`. `None` when that is not
    /// possible, as on a full disk: the command then runs as it would without jobs.
    /// The error is for the model.
    async fn create(
        &self,
        call: &str,
        command: &str,
        cwd: &Path,
    ) -> Result<Option<Box<dyn Job>>, String>;

    /// Returns once a person's message waits for this turn.
    async fn message_arrived(&self);

    /// The jobs of this chat, for the model.
    async fn list(&self) -> Result<String, String>;

    /// Stop a job of this chat for the tool call `call`, and tell how it ended.
    async fn stop(&self, call: &str, number: i64) -> Result<String, String>;

    /// What this chat has not been told yet about its jobs, and about whatever else goes
    /// on without it. What was handed out
    /// once does not come again in this turn.
    async fn news(&self) -> Option<Message>;

    /// These rows are in the session file now.
    async fn saved(&self, rows: &[Message]);
}

/// A command that a call has saved. Dropping it stops the command, unless Ocean is
/// shutting down: then the command goes on as a job.
#[async_trait]
pub trait Job: Send + Sync {
    fn number(&self) -> i64;

    fn folder(&self) -> &Folder;

    /// Gives the command back when its runner cannot be started. The command then runs
    /// as it would without jobs. The error is for the model.
    async fn start(&mut self, command: Command, limit: Duration)
        -> Result<Option<Command>, String>;

    /// Fires when the runner has ended.
    fn ended(&self) -> CancellationToken;

    /// The call returns with the whole result, so the job is over with it.
    fn returned(self: Box<Self>);

    /// The call returns and the command goes on. Its result is owed to the chat.
    async fn goes_on(self: Box<Self>) -> Result<(), String>;
}
