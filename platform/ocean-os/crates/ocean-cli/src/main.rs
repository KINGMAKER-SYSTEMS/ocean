//! `ocean-rs`: the commands of `ocean` without the terminal.

use std::process::ExitCode;

use clap::Parser;

#[derive(Debug, Parser)]
#[command(name = "ocean-rs", about = "Ocean OS agent runtime client")]
struct Cli {
    #[arg(
        long,
        env = "OCEAN_DAEMON_URL",
        default_value = "http://127.0.0.1:4780"
    )]
    url: String,
    /// Working directory / project root for the session.
    /// Overrides OCEAN_PROJECT env var and current directory.
    #[arg(long, env = "OCEAN_PROJECT")]
    project: Option<String>,
    #[command(subcommand)]
    command: ocean_cli::Command,
}

fn main() -> anyhow::Result<ExitCode> {
    let cli = Cli::parse();
    ocean_cli::run(cli.command, &cli.url, cli.project.as_deref(), None)
}
