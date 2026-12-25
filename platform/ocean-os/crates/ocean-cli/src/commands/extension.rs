//! `ocean extension`: local subprocess tool plugin authoring, plus reads and
//! changes of daemon-owned extension state. The daemon does all of that; nothing
//! here touches its extension files. This file only sends GET requests, and
//! `change` sends the rest.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context;
use clap::Subcommand;

use crate::{urlencoding, Daemon};

mod author;
mod change;

/// Attempts while the daemon answers that a writer holds the registry.
const BUSY_READ_ATTEMPTS: u32 = 5;
const BUSY_READ_DELAY: Duration = Duration::from_millis(300);

/// Tool plugin authoring (`plugin.toml`) and extension packages
/// (`ocean-extension.toml`).
#[derive(Debug, Subcommand)]
pub enum ExtensionCmd {
    /// Scaffold a stdio tool plugin in a new directory without running a build.
    ///
    /// This writes a `plugin.toml` tool plugin. An installable extension
    /// package is a different thing: a folder with an `ocean-extension.toml`.
    Init {
        /// Plugin name (lowercase letters, digits and hyphens, starting with a letter).
        name: String,
        /// New project directory (defaults to NAME).
        path: Option<PathBuf>,
    },
    /// Check a local tool plugin's plugin.toml and its entry without running project code.
    ///
    /// It does not check installable extension packages, which have an
    /// `ocean-extension.toml` instead.
    Validate {
        /// Plugin directory containing plugin.toml.
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// List every extension the daemon knows, with its cached runtime status.
    List {
        #[arg(long)]
        project_id: Option<uuid::Uuid>,
    },
    /// Inspect installed/trusted/enabled state without executing package code.
    Inspect {
        id: String,
        #[arg(long)]
        project_id: Option<uuid::Uuid>,
    },
    /// Run static state, digest, manifest, trust, and enablement diagnostics.
    Doctor {
        id: String,
        #[arg(long)]
        project_id: Option<uuid::Uuid>,
    },
    /// Show the daemon's cached runtime status without starting or probing anything.
    Status { id: String },
    #[command(flatten)]
    Change(change::Change),
}

pub(crate) async fn run(daemon: &Daemon<'_>, command: ExtensionCmd) -> anyhow::Result<ExitCode> {
    let (path, project_id) = match command {
        ExtensionCmd::Init { name, path } => {
            author::init(&name, path)?;
            return Ok(ExitCode::SUCCESS);
        }
        ExtensionCmd::Validate { path } => {
            author::validate(&path)?;
            return Ok(ExitCode::SUCCESS);
        }
        ExtensionCmd::Change(change) => return change::run(daemon, change).await,
        ExtensionCmd::List { project_id } => (String::new(), project_id),
        ExtensionCmd::Inspect { id, project_id } => {
            (format!("/{}/inspect", urlencoding(&id)), project_id)
        }
        ExtensionCmd::Doctor { id, project_id } => {
            (format!("/{}/doctor", urlencoding(&id)), project_id)
        }
        ExtensionCmd::Status { id } => (format!("/{}/status", urlencoding(&id)), None),
    };
    let mut url = format!("{}/v1/extensions{path}", daemon.base);
    if let Some(project_id) = project_id {
        url.push_str("?project_id=");
        url.push_str(&project_id.to_string());
    }
    let (status, body) = read(&daemon.client, &url).await?;
    println!("{}", serde_json::to_string_pretty(&body)?);
    check_response(status, &body)?;
    Ok(ExitCode::SUCCESS)
}

/// GET with bounded retries while a writer holds the registry.
async fn read(
    client: &reqwest::Client,
    url: &str,
) -> anyhow::Result<(reqwest::StatusCode, serde_json::Value)> {
    let mut attempt = 1;
    loop {
        let response = client.get(url).send().await?;
        let status = response.status();
        let text = response.text().await.context("read extension response")?;
        let body: serde_json::Value =
            serde_json::from_str(&text).context("decode extension response")?;
        let busy = status == reqwest::StatusCode::SERVICE_UNAVAILABLE
            && body["error"] == "extension_state_busy";
        if !busy || attempt == BUSY_READ_ATTEMPTS {
            return Ok((status, body));
        }
        attempt += 1;
        tokio::time::sleep(BUSY_READ_DELAY).await;
    }
}

fn check_response(status: reqwest::StatusCode, body: &serde_json::Value) -> anyhow::Result<()> {
    anyhow::ensure!(
        status.is_success(),
        "extension request failed with {status}"
    );
    anyhow::ensure!(
        body.get("ok").and_then(serde_json::Value::as_bool) == Some(true),
        "extension diagnostics reported a failure"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        subcmd: ExtensionCmd,
    }

    #[test]
    fn read_commands_parse_without_local_state_access() {
        let project_id = uuid::Uuid::new_v4();
        let args = [
            "extension",
            "inspect",
            "example.phase-one",
            "--project-id",
            &project_id.to_string(),
        ];
        let inspect = Cli::try_parse_from(args).expect("inspect command parses");
        assert!(matches!(
            inspect.subcmd,
            ExtensionCmd::Inspect { id, project_id: Some(parsed) }
                if id == "example.phase-one" && parsed == project_id
        ));

        let doctor = Cli::try_parse_from(["extension", "doctor", "example.phase-one"])
            .expect("doctor command parses");
        assert!(matches!(
            doctor.subcmd,
            ExtensionCmd::Doctor { id, project_id: None } if id == "example.phase-one"
        ));
    }

    #[test]
    fn extension_response_exit_semantics_fail_on_http_or_doctor_error() {
        assert!(check_response(reqwest::StatusCode::OK, &serde_json::json!({"ok": true})).is_ok());
        assert!(check_response(
            reqwest::StatusCode::NOT_FOUND,
            &serde_json::json!({"ok": false, "error": "extension_not_found"})
        )
        .is_err());
        assert!(check_response(
            reqwest::StatusCode::OK,
            &serde_json::json!({"ok": false, "diagnostics": []})
        )
        .is_err());
    }
}
