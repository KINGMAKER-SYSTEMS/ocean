//! `ocean mcp`, and `/mcp` in the terminal: the tool servers (MCP).
//!
//! This changes their entries in `ocean.toml` itself, so that works without a
//! daemon. The connections and the sign-ins are the daemon's. No value of a
//! variable or header is read, taken as an argument or shown.

use std::{
    collections::BTreeSet,
    io::{self, IsTerminal},
    num::{NonZeroU16, NonZeroU32},
    path::PathBuf,
    time::Duration,
};

use anyhow::{bail, ensure, Context};
use ocean_agent::{config_dir_from_env, settings_file, without_value, Settings, ToolServers};
use ocean_mcp::{Logins, McpServerConfig, McpTransportKind, ServerStatus, SignInPage, SignInState};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::{
    owner::{ask, is_here, Owner},
    resolve_cwd, urlencoding, Daemon,
};

mod claude;

const LIST: &str = "mcp.server";

#[derive(Debug, clap::Subcommand)]
pub enum McpCommand {
    /// Connect a server: `add NAME URL`, or `add NAME -- PROGRAM ARGUMENTS`.
    Add(Add),
    /// Show the servers and how they are doing.
    List,
    /// Sign in to a server with a browser.
    Login {
        name: String,
        /// Where the browser ended, for a sign-in that already waits. Needed only
        /// if the browser runs on another machine.
        address: Option<String>,
    },
    /// Forget the login of a server.
    Logout { name: String },
    /// Connect to a server now and show its tools.
    Test { name: String },
    /// Take a server and its login out.
    Remove { name: String },
    /// Take over the servers of Claude Code. The values of variables and headers
    /// are left out; arguments and addresses are copied as they are.
    Import {
        /// Its settings; `~/.claude.json` unless you name another file.
        file: Option<PathBuf>,
    },
}

#[derive(Debug, clap::Args)]
pub struct Add {
    /// ASCII letters, digits and `-`.
    name: String,
    /// The address of a server that is reached over HTTP.
    #[arg(required_unless_present = "program")]
    url: Option<String>,
    /// A header of every request, such as 'Authorization: Bearer ${TOKEN}'. The
    /// value of TOKEN belongs into tools.env.
    #[arg(long = "header", value_name = "HEADER", conflicts_with = "program")]
    headers: Vec<String>,
    /// The id under which the sign-in server knows Ocean.
    #[arg(long, conflicts_with = "program")]
    client_id: Option<String>,
    /// The port the browser returns to after the sign-in.
    #[arg(long, value_name = "PORT", conflicts_with = "program")]
    callback_port: Option<NonZeroU16>,
    /// A right to ask for at the sign-in, instead of what the server suggests.
    #[arg(long = "scope", value_name = "SCOPE", conflicts_with = "program")]
    scopes: Vec<String>,
    /// A variable that the program may see. Its value belongs into tools.env.
    #[arg(long, value_name = "NAME", conflicts_with = "url")]
    env: Vec<String>,
    /// How long one call may run.
    #[arg(long, value_name = "SECONDS")]
    timeout_secs: Option<NonZeroU32>,
    /// Offer only the tools with this name. `*` stands for any text.
    #[arg(long = "tool", value_name = "TOOL")]
    tools: Vec<String>,
    /// Never offer the tools with this name.
    #[arg(long = "deny-tool", value_name = "TOOL")]
    deny_tools: Vec<String>,
    /// The program of a server that runs on this machine, and its arguments.
    #[arg(last = true, conflicts_with = "url")]
    program: Vec<String>,
}

/// What stands after `/mcp`.
#[derive(clap::Parser)]
#[command(name = "/mcp", no_binary_name = true)]
struct Typed {
    #[command(subcommand)]
    command: Option<McpCommand>,
}

/// Where the server of an entry of the file is, whatever Ocean has against the rest.
fn address(entry: &Value) -> Option<String> {
    let text = |key: &str| entry[key].as_str().map(str::to_owned);
    let transport = match entry["transport"].as_str() {
        Some("http") => McpTransportKind::Http,
        _ => McpTransportKind::Stdio,
    };
    let server = McpServerConfig {
        url: text("url"),
        command: text("command"),
        transport,
        ..McpServerConfig::default()
    };
    server.address().map(str::to_owned)
}

/// Where the commands are typed and answered.
pub(crate) struct Front<'a> {
    daemon: &'a Daemon<'a>,
    config_dir: PathBuf,
    /// What stands before a command here.
    prefix: &'static str,
    /// Whether an address can be typed while a sign-in waits.
    reads_stdin: bool,
    say: &'a (dyn Fn(String) + Send + Sync),
}

pub(crate) async fn run(daemon: &Daemon<'_>, command: McpCommand) -> anyhow::Result<()> {
    let front = Front {
        daemon,
        config_dir: config_dir_from_env(),
        prefix: "ocean mcp",
        reads_stdin: true,
        say: &|text| println!("{text}"),
    };
    front.run(command).await
}

pub(crate) async fn run_typed(
    daemon: &Daemon<'_>,
    line: &str,
    say: &(dyn Fn(String) + Send + Sync),
) -> anyhow::Result<()> {
    let words = split(line, cfg!(windows))?;
    let command = match <Typed as clap::Parser>::try_parse_from(words) {
        Ok(typed) => typed.command.unwrap_or(McpCommand::List),
        Err(usage) => bail!("{usage}"),
    };
    let front = Front {
        daemon,
        config_dir: config_dir_from_env(),
        prefix: "/mcp",
        reads_stdin: false,
        say,
    };
    front.run(command).await
}

/// Split a line into words as a shell does. With `keep_backslashes` they stand for
/// themselves, as in the paths of Windows.
fn split(line: &str, keep_backslashes: bool) -> Result<Vec<String>, shell_words::ParseError> {
    if !keep_backslashes {
        return shell_words::split(line);
    }
    // No argument of a program can hold this one.
    const STAND_IN: &str = "\0";
    let words = shell_words::split(&line.replace('\\', STAND_IN))?;
    let words = words.into_iter();
    Ok(words.map(|word| word.replace(STAND_IN, "\\")).collect())
}

impl Front<'_> {
    async fn run(&self, command: McpCommand) -> anyhow::Result<()> {
        match command {
            McpCommand::Add(entry) => self.add(entry).await,
            McpCommand::List => self.list().await,
            McpCommand::Login { name, address } => self.login(&name, address).await,
            McpCommand::Logout { name } => self.logout(&name).await,
            McpCommand::Test { name } => self.test(&name).await,
            McpCommand::Remove { name } => self.remove(&name).await,
            McpCommand::Import { file } => self.import(file).await,
        }
    }

    fn say(&self, text: impl Into<String>) {
        (self.say)(text.into());
    }

    async fn add(&self, entry: Add) -> anyhow::Result<()> {
        self.check_place()?;
        let config = entry.config()?;
        ensure!(
            !self.names().contains(&config.name),
            "there is a tool server `{0}` already; `{1} remove {0}` takes it out",
            config.name,
            self.prefix
        );
        settings_file::put(&self.config_dir, LIST, &config)?;
        let file = self.config_dir.join("ocean.toml");
        self.say(format!("`{}` is now in {}", config.name, file.display()));
        self.ask_for_values([&config]);
        self.tell_daemon(&[&config.name]).await;
        Ok(())
    }

    async fn import(&self, file: Option<PathBuf>) -> anyhow::Result<()> {
        self.check_place()?;
        let file = file.map_or_else(claude::default_file, Ok)?;
        let folder = PathBuf::from(resolve_cwd(self.daemon.project));
        let folder = folder.canonicalize().unwrap_or(folder);
        let mut taken = self.names();
        let mut added = Vec::new();
        for (name, entry) in claude::servers(&file, &folder)? {
            let result = entry.map_err(anyhow::Error::msg).and_then(|entry| {
                let is_new = taken.insert(entry.name.clone());
                ensure!(is_new, "Ocean has a tool server `{}` already", entry.name);
                settings_file::put(&self.config_dir, LIST, &entry)?;
                Ok(entry)
            });
            match result {
                Ok(entry) if entry.name == name => {
                    self.say(format!("`{name}` is taken over"));
                    added.push(entry);
                }
                Ok(entry) => {
                    self.say(format!("`{name}` is taken over as `{}`", entry.name));
                    added.push(entry);
                }
                Err(why) => self.say(format!("`{name}` is left out: {why:#}")),
            }
        }
        if added.is_empty() {
            self.say(format!("Nothing to take over from {}", file.display()));
            return Ok(());
        }
        let doubtful = added.iter().filter(|entry| claude::may_hold_a_key(entry));
        let doubtful: Vec<_> = doubtful.map(|entry| format!("`{}`", entry.name)).collect();
        if !doubtful.is_empty() {
            self.say(format!(
                "Arguments and addresses are copied as they are, and ocean.toml is no place for a \
                 key. Check what it now has for {}.",
                doubtful.join(", ")
            ));
        }
        self.ask_for_values(&added);
        let names: Vec<_> = added.iter().map(|entry| entry.name.as_str()).collect();
        self.tell_daemon(&names).await;
        Ok(())
    }

    async fn remove(&self, name: &str) -> anyhow::Result<()> {
        self.check_place()?;
        let entries = settings_file::read(&self.config_dir, LIST)?;
        let (entry, others): (Vec<_>, Vec<_>) = entries.iter().partition(|e| e["name"] == name);
        let removed = settings_file::remove(&self.config_dir, LIST, name)?;
        ensure!(removed, "there is no tool server `{name}`");
        self.say(format!("`{name}` is removed"));
        // First, so that no sign-in that still waits can save a login afterwards.
        self.tell_daemon(&[]).await;
        let logins = Logins::in_dir(&self.config_dir);
        let mut others = others.into_iter().filter_map(address);
        let mut shared = |place: &String| others.any(|other| logins.are_one(place, &other));
        let place = entry.first().and_then(|entry| address(entry));
        if let Some(place) = place.filter(|place| !shared(place)) {
            if logins.remove(&place).await? {
                self.say("Its login is forgotten.");
            }
        }
        Ok(())
    }

    async fn list(&self) -> anyhow::Result<()> {
        let url = format!("{}/v1/mcp/servers", self.daemon.base);
        let found: ToolServers = ask(self.daemon.client.get(url)).await?;
        if found.servers.is_empty() {
            let prefix = self.prefix;
            self.say(format!(
                "There are no tool servers yet. `{prefix} add NAME URL` connects one, and \
                 `{prefix} import` takes over those of Claude Code."
            ));
        }
        self.show(&found, |_| true);
        Ok(())
    }

    async fn login(&self, name: &str, address: Option<String>) -> anyhow::Result<()> {
        let owner = self.owner()?;
        let path = server_path(name, "login");
        let paste = |address: String| {
            let body = json!({ "address": address });
            ask::<Value>(owner.request(Method::PUT, &path).json(&body))
        };
        let mut typed = None;
        if let Some(address) = address {
            paste(address).await?;
        } else {
            let page: SignInPage = ask(owner.request(Method::POST, &path)).await?;
            self.say(format!(
                "Sign in to `{name}` at {}:\n\n{}\n",
                page.host, page.authorize_url
            ));
            if io::stdout().is_terminal() {
                // Without a browser here, the address above is enough.
                let _ = open::that_detached(&page.authorize_url);
            }
            if self.reads_stdin {
                self.say(
                    "If your browser runs on another machine, it ends at an address that shows \
                     nothing. Paste that address here.",
                );
                typed = Some(typed_lines());
            } else {
                self.say(format!(
                    "If your browser runs on another machine, it ends at an address that shows \
                     nothing. Type `{} login {name}` and that address in quotes.",
                    self.prefix
                ));
            }
        }
        loop {
            let line = async { typed.as_mut()?.recv().await };
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                Some(address) = line => {
                    if let Err(why) = paste(address).await {
                        self.say(format!("{why:#}"));
                    }
                }
            }
            match ask(owner.request(Method::GET, &path)).await? {
                SignInState::Pending => {}
                SignInState::Succeeded => break,
                SignInState::Failed { message } => bail!("the sign-in failed: {message}"),
            }
        }
        self.say(format!("You are signed in to `{name}`."));
        self.test(name).await
    }

    async fn logout(&self, name: &str) -> anyhow::Result<()> {
        #[derive(Deserialize)]
        struct Answer {
            removed: bool,
        }
        let request = self
            .owner()?
            .request(Method::POST, &server_path(name, "logout"));
        let Answer { removed } = ask(request).await?;
        self.say(if removed {
            format!("The login of `{name}` is forgotten.")
        } else {
            format!("`{name}` had no login from a sign-in.")
        });
        Ok(())
    }

    async fn test(&self, name: &str) -> anyhow::Result<()> {
        #[derive(Deserialize)]
        struct Answer {
            server: ServerStatus,
        }
        let request = self
            .owner()?
            .request(Method::POST, &server_path(name, "test"));
        let Answer { server } = ask(request).await?;
        let state = self.describe(&server);
        ensure!(server.state == "ready", "`{name}` {state}");
        let tools = server.tools.iter().map(|tool| {
            // The server chose the name.
            let shown = |c: char| if c.is_control() { ' ' } else { c };
            format!("\n  {}", tool.chars().map(shown).collect::<String>())
        });
        self.say(format!("`{name}` {state}{}", tools.collect::<String>()));
        Ok(())
    }

    fn owner(&self) -> anyhow::Result<Owner> {
        Owner::of(self.daemon, &self.config_dir)
    }

    /// The entries are those of this machine, which a daemon elsewhere never reads.
    fn check_place(&self) -> anyhow::Result<()> {
        ensure!(
            is_here(self.daemon.base),
            "this daemon runs on another machine and has its settings there; change them there"
        );
        Ok(())
    }

    /// The names that entries of `ocean.toml` have, also those that cannot be used.
    fn names(&self) -> BTreeSet<String> {
        let mcp = Settings::load(&self.config_dir).config.mcp;
        let used = mcp.server.into_iter().map(|server| server.name);
        used.chain(mcp.refused.into_keys()).collect()
    }

    /// Say which variables of these entries still need a value, and where.
    fn ask_for_values<'a>(&self, entries: impl IntoIterator<Item = &'a McpServerConfig>) {
        let mut missing = String::new();
        for entry in entries {
            for variable in without_value(&self.config_dir, entry.variables()) {
                let whole = format!("${{{variable}}}");
                let header = entry.headers.iter().find(|(_, value)| **value == whole);
                missing += &format!("\n  {variable}  for `{}`", entry.name);
                if let Some((header, _)) = header {
                    missing += &format!(", the whole value of its header `{header}`");
                }
            }
        }
        if !missing.is_empty() {
            let file = self.config_dir.join("tools.env");
            self.say(format!(
                "These have no value yet. Write each as NAME=VALUE into {}:{missing}",
                file.display()
            ));
        }
    }

    /// Have a daemon that runs take in the changed entries, and show how those
    /// with these `names` are doing.
    async fn tell_daemon(&self, names: &[&str]) {
        let told = async {
            let request = self.owner()?.request(Method::POST, "/v1/mcp/reload");
            ask::<ToolServers>(request).await
        };
        match told.await {
            Ok(found) => self.show(&found, |name| names.contains(&name)),
            Err(why) => self.say(format!(
                "A daemon with these settings takes this in at its next turn or start. It could \
                 not be told now: {why:#}"
            )),
        }
    }

    /// Show the servers whose names are `wanted`, and what is wrong with the entries.
    fn show(&self, found: &ToolServers, wanted: impl Fn(&str) -> bool) {
        let servers = found.servers.iter().filter(|server| wanted(&server.name));
        let servers: Vec<_> = servers.collect();
        let width = servers.iter().map(|server| server.name.len()).max();
        let width = width.unwrap_or_default();
        for server in &servers {
            self.say(format!(
                "{:<width$}  {}",
                server.name,
                self.describe(server)
            ));
        }
        for problem in &found.settings_problems {
            let reason = Some(&problem.reason);
            if !servers
                .iter()
                .any(|server| server.reason.as_ref() == reason)
            {
                self.say(format!("Not in effect: {problem}"));
            }
        }
    }

    fn describe(&self, server: &ServerStatus) -> String {
        let reason = server.reason.as_deref().unwrap_or("no reason is known");
        match (&*server.state, server.tools.len(), server.next_try_in_secs) {
            ("ready", 1, _) => "is ready with 1 tool".into(),
            ("ready", tools, _) => format!("is ready with {tools} tools"),
            ("needs_sign_in", ..) => {
                format!("needs a sign-in: `{} login {}`", self.prefix, server.name)
            }
            ("starting", ..) => "is still starting".into(),
            ("off", ..) => "is turned off".into(),
            (_, _, Some(secs)) => format!("is down: {reason} (next try in {secs} s)"),
            (_, _, None) => format!("is down: {reason}"),
        }
    }
}

impl Add {
    fn config(self) -> anyhow::Result<McpServerConfig> {
        let variable = |name: &String| {
            let plain = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
            !name.is_empty() && name.bytes().all(plain)
        };
        ensure!(
            self.env.iter().all(variable),
            "`--env` takes the name of a variable alone; its value belongs into tools.env"
        );
        let headers = self.headers.iter().map(|header| {
            let (name, value) = header.split_once(':')?;
            Some((name.trim().to_owned(), value.trim().to_owned()))
        });
        let headers = headers.collect::<Option<_>>();
        let mut program = self.program.into_iter();
        Ok(McpServerConfig {
            name: self.name,
            url: self.url,
            headers: headers
                .context("a header is written as 'Authorization: Bearer ${TOKEN}', in quotes")?,
            client_id: self.client_id,
            callback_port: self.callback_port,
            scopes: self.scopes,
            command: program.next(),
            args: program.collect(),
            env: self.env,
            timeout_secs: self.timeout_secs,
            tools: Some(self.tools).filter(|tools| !tools.is_empty()),
            deny_tools: self.deny_tools,
            ..Default::default()
        })
    }
}

fn server_path(name: &str, what: &str) -> String {
    format!("/v1/mcp/servers/{}/{what}", urlencoding(name))
}

/// The lines typed from now on. The thread that reads them holds up nothing: the
/// program ends without it.
fn typed_lines() -> mpsc::UnboundedReceiver<String> {
    let (send, lines) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for line in io::stdin().lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    lines
}

#[cfg(test)]
mod tests {
    use super::split;

    #[test]
    fn a_windows_path_keeps_its_backslashes() {
        let line = r#"add a -- C:\Tools\srv.exe "D:\My Files\x" 'E:\a b' "#;
        let expected = [
            "add",
            "a",
            "--",
            r"C:\Tools\srv.exe",
            r"D:\My Files\x",
            r"E:\a b",
        ];
        assert_eq!(split(line, true).unwrap(), expected);
        assert_eq!(split(r"a\ b", false).unwrap(), ["a b"]);
    }
}
