//! The private network that leads to the door: this computer's Tailscale, and
//! the one port of it that Ocean uses. Its other ports are never touched.

use std::{io, net::IpAddr, path::Path, process::Stdio, time::Duration};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::room_agent_authority::ApiError;

/// How Tailscale knows this computer.
#[derive(PartialEq, Serialize, Deserialize)]
pub(crate) struct Computer {
    /// Its name on the private network, such as `studio.example.ts.net`.
    pub(super) address: String,
    /// The person it is signed in as. A computer signed in by tag has none.
    pub(super) sign_in: Option<String>,
}

/// Who has an address on the private network.
pub(crate) struct Peer {
    /// Its name there, such as `box.example.ts.net`.
    pub(super) name: String,
    /// What it is signed in as if it is not a person's.
    pub(super) tags: Vec<String>,
    pub(super) person: Option<String>,
}

/// Why devices cannot come in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Problem {
    TailscaleMissing,
    SignedOut,
    HttpsOff,
    NeedsPermission,
    /// Another program on this computer listens on the port.
    PortTaken,
    /// Tailscale leads the port somewhere else.
    PortLeadsElsewhere,
    TailscaleFailed,
}

impl Problem {
    /// Its code, and what to do about it.
    pub(super) fn told(self) -> (&'static str, &'static str) {
        match self {
            Self::TailscaleMissing => (
                "tailscale_missing",
                "Tailscale is not installed on this computer. Install it from \
                 https://tailscale.com/download, sign in, then try again.",
            ),
            Self::SignedOut => (
                "signed_out",
                "Tailscale is not connected on this computer. Open Tailscale, sign in, then try \
                 again.",
            ),
            Self::HttpsOff => (
                "https_off",
                "Your Tailscale network gives out no HTTPS certificates. Turn on MagicDNS and \
                 HTTPS Certificates at https://login.tailscale.com/admin/dns, then try again.",
            ),
            Self::NeedsPermission => (
                "needs_permission",
                "This account may not change Tailscale's settings. On Linux run `sudo tailscale \
                 set --operator=$USER` once, on a Mac use an administrator's account, then try \
                 again.",
            ),
            Self::PortTaken => (
                "port_in_use",
                "Another program on this computer uses port 4783. Stop it, then try again.",
            ),
            Self::PortLeadsElsewhere => (
                "port_in_use",
                "Tailscale already uses port 4783 of this computer for something else, which \
                 `tailscale serve status` shows. Take it off that port, then try again.",
            ),
            Self::TailscaleFailed => (
                "tailscale_failed",
                "Tailscale did not do what Ocean asked. Look at its answer in Ocean's log, then \
                 try again.",
            ),
        }
    }
}

impl From<Problem> for ApiError {
    fn from(problem: Problem) -> Self {
        let (code, message) = problem.told();
        Self::conflict(code).saying(message)
    }
}

/// The `tailscale` program of this computer.
#[async_trait]
pub(crate) trait Tailnet: Send + Sync {
    /// What the program prints when it is run with these arguments.
    async fn run(&self, arguments: &[&str]) -> Result<Vec<u8>, Problem>;

    /// What Tailscale says about this computer while it is connected.
    async fn status(&self) -> Result<Value, Problem> {
        let status = match self.run(&["status", "--json"]).await {
            // It fails when the service behind the program does not run.
            Err(Problem::TailscaleFailed) => return Err(Problem::SignedOut),
            printed => parsed(&printed?)?,
        };
        if status["BackendState"] != "Running" {
            return Err(Problem::SignedOut);
        }
        Ok(status)
    }

    async fn computer(&self) -> Result<Computer, Problem> {
        let status = self.status().await?;
        let own = &status["Self"];
        let address = own["DNSName"].as_str().unwrap_or_default();
        let address = address.trim_end_matches('.');
        let certified = status["CertDomains"].as_array();
        if !certified.is_some_and(|names| names.iter().any(|name| name == address)) {
            return Err(Problem::HttpsOff);
        }
        let by_tag = own["Tags"].as_array().is_some_and(|tags| !tags.is_empty());
        let person = status["User"][own["UserID"].to_string()]["LoginName"].as_str();
        let sign_in = match person.filter(|person| !person.is_empty()) {
            _ if by_tag => None,
            Some(person) => Some(person.to_string()),
            None => {
                tracing::warn!("tailscale does not say who this computer is signed in as");
                return Err(Problem::TailscaleFailed);
            }
        };
        Ok(Computer {
            address: address.to_string(),
            sign_in,
        })
    }

    /// The addresses that other computers see when this one calls them.
    async fn addresses(&self) -> Result<Vec<IpAddr>, Problem> {
        let own = self.status().await?["Self"]["TailscaleIPs"].take();
        let own: Vec<IpAddr> = serde_json::from_value(own).unwrap_or_default();
        if own.is_empty() {
            tracing::warn!("tailscale does not say which addresses this computer has");
            return Err(Problem::TailscaleFailed);
        }
        Ok(own)
    }

    async fn whois(&self, address: IpAddr) -> Result<Peer, Problem> {
        let address = address.to_string();
        let known = parsed(&self.run(&["whois", "--json", &address]).await?)?;
        let name = known["Node"]["Name"].as_str().unwrap_or_default();
        let name = name.trim_end_matches('.');
        if name.is_empty() {
            tracing::warn!("tailscale does not say who has an address");
            return Err(Problem::TailscaleFailed);
        }
        let tags = known["Node"]["Tags"].as_array().into_iter().flatten();
        let tags: Vec<_> = tags.filter_map(Value::as_str).map(String::from).collect();
        let person = known["UserProfile"]["LoginName"].as_str();
        let person = person.filter(|person| !person.is_empty() && tags.is_empty());
        Ok(Peer {
            name: name.to_string(),
            person: person.map(String::from),
            tags,
        })
    }

    /// Whether Tailscale leads this port to the door. It is an error if it uses
    /// the port for anything else.
    async fn leads_here(&self, port: u16) -> Result<bool, Problem> {
        let config = parsed(&self.run(&["serve", "status", "--json"]).await?)?;
        let key = port.to_string();
        let end = format!(":{port}");
        let ours = json!({ "/": { "Proxy": door(port) } });
        let used = &config["TCP"][&key];
        let web = used.is_null() || used["HTTPS"] == true;
        let mut sites = entries(&config["Web"]).filter(|(name, _)| name.ends_with(&end));
        // `tailscale serve` without `--bg` has the port for as long as it runs.
        let mut running = entries(&config["Foreground"]);
        if !web
            || sites.any(|(_, site)| site["Handlers"] != ours)
            || running.any(|(_, config)| !config["TCP"][&key].is_null())
        {
            return Err(Problem::PortLeadsElsewhere);
        }
        Ok(!used.is_null())
    }

    /// Lead the port to the door, unless something else has it.
    async fn lead_here(&self, port: u16) -> Result<(), Problem> {
        self.leads_here(port).await?;
        let https = format!("--https={port}");
        let said = self
            .run(&["serve", "--bg", "--yes", &https, &door(port)])
            .await?;
        // It can also end well and ask to visit a web page first.
        if self.leads_here(port).await? {
            return Ok(());
        }
        let said = String::from_utf8_lossy(&said);
        tracing::warn!(%said, "tailscale did not lead the port to the door");
        Err(Problem::TailscaleFailed)
    }

    /// Stop leading the port to the door.
    async fn lead_away(&self, port: u16) -> Result<(), Problem> {
        match self.leads_here(port).await {
            Ok(true) => {
                let https = format!("--https={port}");
                self.run(&["serve", &https, "off"]).await.map(drop)
            }
            // Then there is nothing of ours to remove.
            Ok(false) | Err(Problem::TailscaleMissing | Problem::PortLeadsElsewhere) => Ok(()),
            Err(problem) => Err(problem),
        }
    }
}

fn door(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

fn parsed(printed: &[u8]) -> Result<Value, Problem> {
    serde_json::from_slice(printed).map_err(|error| {
        tracing::warn!(%error, "tailscale did not print JSON");
        Problem::TailscaleFailed
    })
}

/// Of anything but an object, none.
fn entries(value: &Value) -> impl Iterator<Item = (&String, &Value)> {
    value.as_object().into_iter().flatten()
}

/// Where Homebrew, a Linux package and the Mac app put the program. It is not
/// looked up by name, so nothing else can take its place.
const PLACES: [&str; 4] = [
    "/opt/homebrew/bin/tailscale",
    "/usr/local/bin/tailscale",
    "/usr/bin/tailscale",
    "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
];

/// Turning access on can wait for a web page that nobody visits.
const LIMIT: Duration = Duration::from_secs(20);

pub(crate) struct Tailscale;

#[async_trait]
impl Tailnet for Tailscale {
    async fn run(&self, arguments: &[&str]) -> Result<Vec<u8>, Problem> {
        let program = PLACES.iter().map(Path::new).find(|place| place.is_file());
        run(program.ok_or(Problem::TailscaleMissing)?, arguments).await
    }
}

async fn run(program: &Path, arguments: &[&str]) -> Result<Vec<u8>, Problem> {
    let mut command = tokio::process::Command::new(program);
    command
        .args(arguments)
        // Without it the program inside the Mac app opens the app's window.
        .env("TAILSCALE_BE_CLI", "1")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let ended = tokio::time::timeout(LIMIT, command.output()).await;
    let said = match ended.unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into())) {
        Ok(output) if output.status.success() => return Ok(output.stdout),
        Ok(output) => String::from_utf8_lossy(&output.stderr).into_owned(),
        Err(error) => error.to_string(),
    };
    tracing::warn!(?arguments, %said, "tailscale failed");
    if said.contains("Access denied") {
        Err(Problem::NeedsPermission)
    } else {
        Err(Problem::TailscaleFailed)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    async fn shell(script: &str) -> Result<Vec<u8>, Problem> {
        run(Path::new("/bin/sh"), &["-c", script]).await
    }

    #[tokio::test]
    async fn the_program_answers_or_says_why_not() {
        let printed = shell("cat; printf '%s' \"$TAILSCALE_BE_CLI\"").await;
        assert_eq!(printed, Ok(b"1".to_vec()));
        let denied = shell("echo 'Access denied: serve config denied' >&2; exit 1").await;
        assert_eq!(denied, Err(Problem::NeedsPermission));
        let failed = shell("echo '{}'; echo 'is Tailscale running?' >&2; exit 1").await;
        assert_eq!(failed, Err(Problem::TailscaleFailed));
    }

    #[tokio::test(start_paused = true)]
    async fn a_program_that_waits_is_stopped() {
        let started = tokio::time::Instant::now();
        let stopped = shell("exec sleep 600").await;
        assert_eq!(stopped, Err(Problem::TailscaleFailed));
        assert_eq!(started.elapsed().as_secs(), LIMIT.as_secs());
    }
}
