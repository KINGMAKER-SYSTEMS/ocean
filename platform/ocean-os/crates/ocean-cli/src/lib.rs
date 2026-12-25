//! The commands of `ocean`, and of its second name `ocean-rs`.

use std::process::ExitCode;

use chrono::{DateTime, Utc};
use ocean_core::SessionId;

pub mod once;

mod commands {
    pub(crate) mod agents;
    pub(crate) mod doctor;
    pub(crate) mod extension;
    pub(crate) mod health;
    mod hook_sample;
    pub(crate) mod hooks;
    pub(crate) mod hub;
    pub(crate) mod mcp;
    pub(crate) mod notify;
    pub(crate) mod onboard;
    pub(crate) mod prompt;
    pub(crate) mod restore;
    pub(crate) mod sessions;
}
use commands::{
    agents, doctor, extension, health, hooks, hub, mcp, notify, onboard, prompt, restore, sessions,
};

pub use doctor::size as disk_size;
pub use notify::{call_for_permission, AskingChat, Call};

mod owner;

#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Say what is wrong with this Ocean and how to fix it. Works without a daemon.
    Doctor(doctor::Args),
    /// List the copies of the data, unpack one, or put one back.
    Restore(restore::Args),
    /// Ask the daemon whether it runs.
    Health,
    /// Run one turn and print the answer.
    Prompt(prompt::Args),
    /// List the sessions of the project as JSON.
    Sessions,
    /// Print one session as JSON.
    Session { id: SessionId },
    /// Author subprocess tool plugins, or show and change the daemon's extensions.
    Extension {
        #[command(subcommand)]
        subcmd: extension::ExtensionCmd,
    },
    /// Onboard onto Ocean: verify a bedrock API token and print what to set.
    /// The interactive initiation surface — run it with no flags and it walks
    /// you through entering the URL + token; or pass `--bedrock-url`/`--token`
    /// (or set OCEAN_BEDROCK_URL / OCEAN_BEDROCK_TOKEN). Hits
    /// `<bedrock-url>/api/v1/info`, and on success prints the resolved principal
    /// plus the two env exports to add to your shell.
    Onboard(onboard::Args),
    /// Agent folder (folder-as-agent) management.
    Agents {
        #[command(subcommand)]
        subcmd: agents::AgentsCmd,
    },
    /// Let Ocean run a program when something happens, try it out and see its last runs.
    Hooks {
        #[command(subcommand)]
        command: hooks::HooksCommand,
    },
    /// Let other machines borrow the logins of this one.
    Hub {
        #[command(subcommand)]
        command: hub::HubCommand,
    },
    /// Connect tool servers (MCP), sign in to them, test them and take them out.
    Mcp {
        #[command(subcommand)]
        command: mcp::McpCommand,
    },
    /// Show a desktop alert for the hook payload on stdin. `ocean hooks add
    /// tell-me` sets this up.
    Notify,
}

/// The daemon that a command talks to.
struct Daemon<'a> {
    client: reqwest::Client,
    /// Its URL, without a slash at the end.
    base: &'a str,
    project: Option<&'a str>,
}

impl<'a> Daemon<'a> {
    fn at(url: &'a str, project: Option<&'a str>) -> Self {
        Self {
            client: reqwest::Client::new(),
            base: url.trim_end_matches('/'),
            project,
        }
    }
}

/// Runs a command to its end. `revision` is the commit that this program was built
/// from, if it knows.
pub fn run(
    command: Command,
    url: &str,
    project: Option<&str>,
    revision: Option<&'static str>,
) -> anyhow::Result<ExitCode> {
    let daemon = Daemon::at(url, project);
    tokio::runtime::Runtime::new()?.block_on(async {
        match command {
            Command::Doctor(args) => return doctor::run(&daemon, revision, args).await,
            Command::Agents { subcmd } => return agents::run(subcmd),
            Command::Extension { subcmd } => return extension::run(&daemon, subcmd).await,
            Command::Restore(args) => restore::run(args),
            Command::Hooks { command } => hooks::run(&daemon, command).await,
            Command::Hub { command } => hub::run(command),
            Command::Mcp { command } => mcp::run(&daemon, command).await,
            Command::Notify => notify::run(),
            Command::Health => health::run(&daemon).await,
            Command::Prompt(args) => prompt::run(&daemon, args).await,
            Command::Sessions => sessions::list(&daemon).await,
            Command::Session { id } => sessions::show(&daemon, id).await,
            Command::Onboard(args) => onboard::run(&daemon, args).await,
        }
        .map(|()| ExitCode::SUCCESS)
    })
}

/// Runs what is typed after `/mcp` in the terminal, as `ocean mcp` would, and
/// hands over what that would print, piece by piece. Without a command it lists
/// the servers.
pub async fn typed_mcp(
    line: &str,
    url: &str,
    project: &str,
    say: impl Fn(String) + Send + Sync,
) -> anyhow::Result<()> {
    mcp::run_typed(&Daemon::at(url, Some(project)), line, &say).await
}

fn resolve_cwd(project: Option<&str>) -> String {
    // OCEAN_PROJECT env var takes lowest precedence among explicit overrides
    if let Some(path) = project.filter(|p| !p.is_empty()) {
        return path.to_string();
    }
    if let Ok(path) = std::env::var("OCEAN_PROJECT") {
        if !path.is_empty() {
            return path;
        }
    }
    std::env::current_dir()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// How long ago something was, in the largest unit that fits.
fn ago(time: DateTime<Utc>) -> String {
    match (Utc::now() - time).num_minutes() {
        ..1 => "just now".to_owned(),
        minutes => format!("{} ago", span(minutes)),
    }
}

fn span(minutes: i64) -> String {
    let (number, unit) = match minutes {
        ..1 => return "less than a minute".to_owned(),
        1..120 => (minutes, "minute"),
        120..2880 => (minutes / 60, "hour"),
        _ => (minutes / 60 / 24, "day"),
    };
    let s = if number == 1 { "" } else { "s" };
    format!("{number} {unit}{s}")
}

fn urlencoding(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        let safe = byte.is_ascii_alphanumeric()
            || byte == b'-'
            || byte == b'_'
            || byte == b'.'
            || byte == b'~';
        if safe {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urlencoding_keeps_unreserved_and_percent_encodes_the_rest() {
        // The RFC 3986 unreserved set (alnum plus -_.~) passes through.
        assert_eq!(urlencoding("AZaz09-_.~"), "AZaz09-_.~");
        // Path separators and spaces are encoded in cwd queries and paths.
        assert_eq!(urlencoding("/home/me/my dir"), "%2Fhome%2Fme%2Fmy%20dir");
        // Reserved characters must not leak into the query string.
        assert_eq!(urlencoding("a&b=c?d#e"), "a%26b%3Dc%3Fd%23e");
        // Multi-byte UTF-8 encodes every byte with uppercase hex.
        assert_eq!(urlencoding("é"), "%C3%A9");
        // Empty input stays empty.
        assert_eq!(urlencoding(""), "");
    }
}
