//! The tool servers in the settings of Claude Code. The values of `env` and
//! `headers` are secrets and are thrown away while the file is parsed.

use std::{
    collections::BTreeMap,
    fs,
    num::NonZeroU16,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context};
use ocean_mcp::McpServerConfig;
use reqwest::Url;
use serde::{de::IgnoredAny, Deserialize};

/// Only the names of these are kept.
type Names = BTreeMap<String, IgnoredAny>;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct File {
    mcp_servers: BTreeMap<String, Lenient<Server>>,
    projects: BTreeMap<String, Lenient<Project>>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Project {
    mcp_servers: BTreeMap<String, Lenient<Server>>,
}

/// A part that may have another form without spoiling the rest of the file.
#[derive(Deserialize)]
#[serde(untagged)]
enum Lenient<T> {
    Known(T),
    Other(IgnoredAny),
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Server {
    #[serde(rename = "type")]
    kind: Option<String>,
    command: Option<String>,
    args: Vec<String>,
    env: Names,
    url: Option<String>,
    headers: Names,
    oauth: OAuth,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct OAuth {
    client_id: Option<String>,
    callback_port: Option<NonZeroU16>,
}

/// A server by its name there, and as an entry for Ocean or why it cannot be one.
pub(super) type Found = (String, Result<McpServerConfig, &'static str>);

pub(super) fn default_file() -> anyhow::Result<PathBuf> {
    let home = std::env::home_dir().context("there is no home folder; name the file")?;
    Ok(home.join(".claude.json"))
}

/// The servers for all folders and those for `folder`, which win.
pub(super) fn servers(file: &Path, folder: &Path) -> anyhow::Result<Vec<Found>> {
    let text = fs::read(file).with_context(|| format!("read {}", file.display()))?;
    // The parser's own error could quote a value.
    let parsed = serde_json::from_slice(&text);
    let File {
        mcp_servers: mut servers,
        mut projects,
    } = parsed.map_err(|error| {
        let (line, file) = (error.line(), file.display());
        anyhow::anyhow!("{file}, line {line}: these are not settings of Claude Code")
    })?;
    match projects.remove(&*folder.to_string_lossy()) {
        Some(Lenient::Known(project)) => servers.extend(project.mcp_servers),
        Some(Lenient::Other(_)) => {
            bail!(
                "{}: what it has for this folder cannot be read",
                file.display()
            )
        }
        None => {}
    }
    let servers = servers.into_iter();
    Ok(servers
        .map(|(name, server)| {
            let entry = match server {
                Lenient::Known(server) => server.for_ocean(&name),
                Lenient::Other(_) => Err("its entry cannot be read"),
            };
            (name, entry)
        })
        .collect())
}

/// Whether the parts of an entry that were copied leave room for a key.
pub(super) fn may_hold_a_key(entry: &McpServerConfig) -> bool {
    let url = entry.url.as_deref().and_then(|url| Url::parse(url).ok());
    !entry.args.is_empty()
        || url.is_some_and(|url| {
            // Some have it in the path, as in `/s/KEY/mcp`.
            url.query().is_some()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.path().trim_matches('/').contains('/')
        })
}

impl Server {
    fn for_ocean(self, name: &str) -> Result<McpServerConfig, &'static str> {
        let texts = self.command.iter().chain(&self.url).chain(&self.args);
        if texts.into_iter().any(|text| text.contains("${")) {
            return Err("its command or address holds a ${VARIABLE}, which Ocean does not fill in");
        }
        let command = self.command.as_deref().map(Path::new);
        if command.is_some_and(|command| command.file_stem() == Some("ocean-mcp".as_ref())) {
            return Err("it is Ocean itself");
        }
        let usual = if self.url.is_some() { "http" } else { "stdio" };
        let is_remote = match self.kind.as_deref().unwrap_or(usual) {
            "stdio" => false,
            "http" => true,
            "sse" => return Err("it uses SSE, an older transport that Ocean does not speak"),
            _ => return Err("Ocean does not know servers of this type"),
        };
        let plain = |c: char| if c.is_ascii_alphanumeric() { c } else { '-' };
        let name: String = name.chars().map(plain).collect();
        Ok(if is_remote {
            let header = |header: String| {
                let variable = format!("{name}_{header}").to_ascii_uppercase();
                let variable = variable.replace(|c: char| !c.is_ascii_alphanumeric(), "_");
                (header, format!("${{{variable}}}"))
            };
            // A server with headers has its login there.
            let oauth = if self.headers.is_empty() {
                self.oauth
            } else {
                OAuth::default()
            };
            McpServerConfig {
                client_id: oauth.client_id,
                callback_port: oauth.callback_port,
                headers: self.headers.into_keys().map(header).collect(),
                url: self.url,
                name,
                ..Default::default()
            }
        } else {
            McpServerConfig {
                command: self.command,
                args: self.args,
                env: self.env.into_keys().collect(),
                name,
                ..Default::default()
            }
        })
    }
}
