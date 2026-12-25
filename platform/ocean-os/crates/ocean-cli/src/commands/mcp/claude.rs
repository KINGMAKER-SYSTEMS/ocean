//! The tool servers in the settings of Claude Code. The values of `env` and
//! `headers` are skipped, never kept, because they are secrets.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::Context;
use ocean_mcp::McpServerConfig;
use serde::{de::IgnoredAny, Deserialize};

/// Only the names of these are read.
type Names = BTreeMap<String, IgnoredAny>;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct File {
    mcp_servers: BTreeMap<String, Server>,
    projects: BTreeMap<String, Project>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Project {
    mcp_servers: BTreeMap<String, Server>,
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
    if let Some(project) = projects.remove(&*folder.to_string_lossy()) {
        servers.extend(project.mcp_servers);
    }
    let servers = servers.into_iter();
    Ok(servers
        .map(|(name, server)| {
            let entry = server.for_ocean(&name);
            (name, entry)
        })
        .collect())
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
            McpServerConfig {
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
