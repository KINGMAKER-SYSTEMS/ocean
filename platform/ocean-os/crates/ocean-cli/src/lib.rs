//! The commands that `ocean` and `ocean-rs` share. They work without a daemon.

mod commands {
    pub(crate) mod hooks;
    pub(crate) mod notify;
}
use commands::{hooks, notify};

#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Let Ocean run a program when something happens.
    Hooks {
        #[command(subcommand)]
        command: hooks::HooksCommand,
    },
    /// Show a desktop alert for the hook payload on stdin. `ocean hooks add
    /// tell-me` sets this up.
    Notify,
}

pub fn run(command: Command) -> anyhow::Result<()> {
    match command {
        Command::Hooks { command } => hooks::run(command),
        Command::Notify => notify::run(),
    }
}
