//! Configuration for MCP servers — the `[[mcp.server]]` array folded into
//! Ocean's daemon config TOML.
//!
//! Secrets are referenced **by name only**, in `env` and in `headers`. The file
//! never holds a secret value; at every attempt to connect, each name is looked
//! up in the daemon's process environment and in `tools.env`. A server program
//! whose variable has no value still starts, since the variable may be optional;
//! a header without its value is never sent.

use std::collections::BTreeMap;
use std::num::{NonZeroU16, NonZeroU32};
use std::time::Duration;

use anyhow::{ensure, Context};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};

/// Which transport to use for a server: `stdio` (spawn a child process) or
/// `http` (the MCP streamable-HTTP transport).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpTransportKind {
    #[default]
    Stdio,
    /// Needed only when `command` holds the address; `url` says it by itself.
    Http,
}

/// One MCP server entry from `[[mcp.server]]`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct McpServerConfig {
    /// Stable short name; namespaces this server's tools as `mcp__<name>__<tool>`
    /// and identifies it in logs. Required, unique.
    pub name: String,

    #[serde(skip_serializing_if = "is_default")]
    pub transport: McpTransportKind,

    /// The address of a server that is reached over HTTP.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,

    /// Executable to launch, e.g. `npx`. With `transport = "http"`, the address.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,

    /// Arguments to the executable. e.g. `["-y", "@modelcontextprotocol/server-brave-search"]`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,

    /// Names of environment variables this server needs (secrets). Resolved by
    /// name at spawn and injected into the child, which otherwise gets only a
    /// basic environment. NEVER put secret *values* here — names only.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,

    /// How long one tool call may run, in seconds. Without it the general tool
    /// limit applies (`OCEAN_TOOL_TIMEOUT_SECS`, 600 seconds by default).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<NonZeroU32>,

    /// Offer only these tools. `*` in a name stands for any text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,

    /// Never offer these tools, also when `tools` names them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deny_tools: Vec<String>,

    /// Set false to keep an entry in the manifest but skip launching it.
    #[serde(skip_serializing_if = "Clone::clone")]
    pub enabled: bool,

    /// Headers for every HTTP request, e.g. `Authorization = "Bearer ${TOKEN}"`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,

    /// The id under which the server's sign-in server knows Ocean, if it does not
    /// take up new programs by itself. It is not a secret.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,

    /// What the login may do, instead of what the server asks for.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,

    /// The port the browser returns to after the sign-in, if the sign-in server
    /// knows Ocean by one exact address: `http://localhost:<port>/callback`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callback_port: Option<NonZeroU16>,

    /// Not a setting: `[web_search]` sends queries here. They go to exactly this
    /// address, so no redirect is followed.
    #[serde(skip)]
    pub web_search: bool,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            transport: McpTransportKind::default(),
            url: None,
            command: None,
            args: Vec::new(),
            env: Vec::new(),
            timeout_secs: None,
            tools: None,
            deny_tools: Vec::new(),
            enabled: true,
            headers: BTreeMap::new(),
            client_id: None,
            scopes: Vec::new(),
            callback_port: None,
            web_search: false,
        }
    }
}

impl McpServerConfig {
    /// Where the server is, if it is reached over HTTP.
    pub fn address(&self) -> Option<&str> {
        let command = self.command.as_deref();
        self.url
            .as_deref()
            .or(command.filter(|_| self.transport == McpTransportKind::Http))
    }

    /// What identifies the server itself, whatever else the entry says.
    pub(crate) fn target(&self) -> (Option<&str>, &[String]) {
        (self.address().or(self.command.as_deref()), &self.args)
    }

    /// Whether the entry itself says how to log in, so that no sign-in is needed.
    pub(crate) fn has_login(&self) -> bool {
        let address = self.address().and_then(|address| address.parse().ok());
        !self.headers.is_empty()
            || address.is_some_and(|address: reqwest::Url| {
                !address.username().is_empty() || address.password().is_some()
            })
    }

    /// How long one call may run, if the entry says so.
    pub(crate) fn call_limit(&self) -> Option<Duration> {
        self.timeout_secs
            .map(|secs| Duration::from_secs(secs.get().into()))
    }

    /// The names of the variables whose values the server needs.
    pub fn variables(&self) -> Vec<&str> {
        let headers = self.headers.values().filter_map(|value| named_value(value));
        let env = self.env.iter().map(String::as_str);
        env.chain(headers.map(|(_, name)| name)).collect()
    }

    /// Refuse settings that cannot work. An entry that is turned off only needs
    /// its name. The error quotes nothing, as anything may be a secret.
    pub fn check(&self) -> anyhow::Result<()> {
        ensure!(!self.name.is_empty(), "`name` is missing");
        ensure!(
            is_server_name(&self.name),
            "`name` can only have ASCII letters, digits and `-`"
        );
        if !self.enabled {
            return Ok(());
        }
        let given = |value: &Option<String>| value.as_ref().is_some_and(|v| !v.trim().is_empty());
        ensure!(
            self.url.is_none() || self.command.is_none(),
            "it has both `url` and `command`; keep one"
        );
        ensure!(
            given(&self.url) || given(&self.command),
            "it needs a `url` or a `command`"
        );
        let signs_in =
            self.client_id.is_some() || !self.scopes.is_empty() || self.callback_port.is_some();
        let Some(address) = self.address() else {
            ensure!(
                self.headers.is_empty(),
                "`headers` are for a server with a `url`"
            );
            ensure!(
                !signs_in,
                "`client_id`, `scopes` and `callback_port` are for a server with a `url`"
            );
            return Ok(());
        };
        let web = |url: reqwest::Url| matches!(url.scheme(), "http" | "https");
        ensure!(
            reqwest::Url::parse(address.trim()).is_ok_and(web),
            "its address is not a valid http:// or https:// address"
        );
        ensure!(
            self.headers
                .keys()
                .all(|name| HeaderName::from_bytes(name.as_bytes()).is_ok()),
            "`headers` has something that is not the name of a header"
        );
        ensure!(
            self.headers
                .values()
                .all(|value| named_value(value).is_some()),
            "a value is written out in `headers`; put it into tools.env and name it here, as in \
             \"Bearer ${{NAME}}\""
        );
        ensure!(
            !(signs_in && self.has_login()),
            "`client_id`, `scopes` and `callback_port` are for a sign-in in the browser, and it \
             has a login already"
        );
        ensure!(
            self.client_id.as_deref() != Some(""),
            "`client_id` is empty"
        );
        Ok(())
    }

    /// Whether the agent may see the server's tool `name`.
    pub(crate) fn admits(&self, name: &str) -> bool {
        let listed = |patterns: &[String]| patterns.iter().any(|pattern| fits(pattern, name));
        self.tools.as_deref().is_none_or(listed) && !listed(&self.deny_tools)
    }

    /// Resolve this server's declared env-var names against `lookup` (normally
    /// `std::env::var`). Returns the `(name, value)` pairs to inject and the
    /// list of names that were missing. Values are never logged by this code.
    pub fn resolve_env<F>(&self, mut lookup: F) -> (Vec<(String, String)>, Vec<String>)
    where
        F: FnMut(&str) -> Option<String>,
    {
        let mut resolved = Vec::new();
        let mut missing = Vec::new();
        for name in &self.env {
            match lookup(name) {
                Some(v) if !v.is_empty() => resolved.push((name.clone(), v)),
                _ => missing.push(name.clone()),
            }
        }
        (resolved, missing)
    }

    /// The headers with their values filled in. An error names the variable.
    pub(crate) fn resolve_headers(
        &self,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> anyhow::Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        for (header, value) in &self.headers {
            let (scheme, name) = named_value(value).context("a header does not name its value")?;
            let secret = lookup(name)
                .filter(|secret| !secret.is_empty())
                .with_context(|| format!("{name} has no value"))?;
            let mut value = HeaderValue::from_str(&format!("{scheme}{secret}"))
                .ok()
                .with_context(|| format!("the value of {name} does not fit into a header"))?;
            value.set_sensitive(true);
            headers.insert(HeaderName::from_bytes(header.as_bytes())?, value);
        }
        Ok(headers)
    }
}

fn is_default(kind: &McpTransportKind) -> bool {
    *kind == McpTransportKind::default()
}

/// Anything else in a name, above all `__`, would make `mcp__<name>__<tool>`
/// ambiguous.
pub fn is_server_name(name: &str) -> bool {
    let plain = |c: u8| c.is_ascii_alphanumeric() || c == b'-';
    !name.is_empty() && name.bytes().all(plain)
}

/// Split `Bearer ${NAME}` into `Bearer ` and `NAME`. None if anything else is
/// written out, because that could be the secret itself.
fn named_value(value: &str) -> Option<(&str, &str)> {
    let (scheme, name) = value.strip_suffix('}')?.split_once("${")?;
    let word = scheme.strip_suffix(' ').unwrap_or(scheme);
    let scheme_fits = word.len() <= 16
        && word.bytes().all(|c| c.is_ascii_alphabetic())
        && word.is_empty() == scheme.is_empty();
    let name_fits =
        !name.is_empty() && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_');
    (scheme_fits && name_fits).then_some((scheme, name))
}

/// Whether `name` fits `pattern`, in which `*` stands for any text, also none.
fn fits(pattern: &str, name: &str) -> bool {
    let Some((start, rest)) = pattern.split_once('*') else {
        return pattern == name;
    };
    name.strip_prefix(start).is_some_and(|name| {
        (0..=name.len())
            .filter(|at| name.is_char_boundary(*at))
            .any(|at| fits(rest, &name[at..]))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mcp_server_section_from_toml() {
        // The shape as it appears folded into the daemon config.
        let toml = r#"
            [[mcp.server]]
            name = "brave"
            command = "npx"
            args = ["-y", "@modelcontextprotocol/server-brave-search"]
            env = ["BRAVE_API_KEY"]

            [[mcp.server]]
            name = "linear"
            command = "npx"
            args = ["-y", "@tacticlaunch/mcp-linear"]
            env = ["LINEAR_API_KEY"]
            timeout_secs = 90
            enabled = false
        "#;

        #[derive(Deserialize)]
        struct Wrapper {
            mcp: Mcp,
        }
        #[derive(Deserialize)]
        struct Mcp {
            server: Vec<McpServerConfig>,
        }

        let parsed: Wrapper = toml::from_str(toml).unwrap();
        let servers = parsed.mcp.server;
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[0].name, "brave");
        assert_eq!(servers[0].command.as_deref(), Some("npx"));
        assert_eq!(servers[0].transport, McpTransportKind::Stdio);
        assert!(servers[0].enabled, "enabled defaults to true");
        assert_eq!(servers[0].env, vec!["BRAVE_API_KEY".to_string()]);
        assert!(!servers[1].enabled, "explicit enabled=false respected");
        assert_eq!(servers[0].timeout_secs, None);
        assert_eq!(servers[1].timeout_secs, NonZeroU32::new(90));
        assert!(
            toml::from_str::<McpServerConfig>("name = \"x\"\ntimeout_secs = 0").is_err(),
            "a limit of zero would stop every call"
        );
    }

    #[test]
    fn resolve_env_separates_present_from_missing_and_never_inlines() {
        let cfg = McpServerConfig {
            env: vec![
                "PRESENT_KEY".into(),
                "MISSING_KEY".into(),
                "EMPTY_KEY".into(),
            ],
            ..Default::default()
        };
        let (resolved, missing) = cfg.resolve_env(|name| match name {
            "PRESENT_KEY" => Some("secret-value".into()),
            "EMPTY_KEY" => Some(String::new()),
            _ => None,
        });
        assert_eq!(
            resolved,
            vec![("PRESENT_KEY".into(), "secret-value".into())]
        );
        // Empty value is treated as missing (a blank secret is not a secret).
        assert!(missing.contains(&"MISSING_KEY".to_string()));
        assert!(missing.contains(&"EMPTY_KEY".to_string()));
    }

    fn remote(toml: &str) -> McpServerConfig {
        toml::from_str(&format!("name = \"x\"\n{toml}")).unwrap()
    }

    #[test]
    fn an_address_can_stand_in_url_or_as_before_in_command() {
        for toml in [
            "url = \"https://a.test/mcp\"",
            "transport = \"http\"\ncommand = \"https://a.test/mcp\"",
        ] {
            let cfg = remote(toml);
            assert_eq!(cfg.address(), Some("https://a.test/mcp"));
            cfg.check().unwrap();
        }
        assert_eq!(remote("command = \"npx\"").address(), None);
        remote("command = \"npx\"").check().unwrap();
    }

    #[test]
    fn settings_that_cannot_work_are_named_without_their_values() {
        for (toml, expected) in [
            ("", "needs a `url` or a `command`"),
            ("command = \" \"", "needs a `url` or a `command`"),
            ("url = \"https://a.test\"\ncommand = \"npx\"", "both"),
            ("url = \"ftp://user:hunter2@a.test\"", "address"),
            ("transport = \"http\"\ncommand = \"npx\"", "address"),
            ("command = \"npx\"\nheaders = {A = \"${B}\"}", "`url`"),
            (
                "url = \"https://a.test\"\nheaders = {\"a hunter2\" = \"${B}\"}",
                "name of a header",
            ),
            ("command = \"npx\"\nclient_id = \"hunter2\"", "`url`"),
            ("command = \"npx\"\nscopes = [\"hunter2\"]", "`url`"),
            ("url = \"https://a.test\"\nclient_id = \"\"", "`client_id`"),
            (
                "url = \"https://a.test\"\ncallback_port = 1\nheaders = {A = \"${B}\"}",
                "has a login already",
            ),
            (
                "url = \"https://user:hunter2@a.test\"\nclient_id = \"hunter2\"",
                "has a login already",
            ),
        ] {
            let problem = remote(toml).check().unwrap_err().to_string();
            assert!(problem.contains(expected), "{toml}: {problem}");
            assert!(!problem.contains("hunter2"), "{problem}");
        }
        remote("enabled = false").check().unwrap();
        for name in ["", "a__b", "a_b", "a b", "ä"] {
            let mut cfg = remote("command = \"npx\"");
            cfg.name = name.into();
            let problem = cfg.check().unwrap_err().to_string();
            assert!(problem.contains("`name`"), "{name:?}: {problem}");
        }
    }

    #[test]
    fn a_sign_in_can_be_prepared_in_the_settings() {
        let cfg = remote(
            "url = \"https://a.test\"\nclient_id = \"1.2\"\nscopes = [\"a:read\"]\ncallback_port = 3118",
        );
        cfg.check().unwrap();
        assert!(!cfg.has_login());
        assert_eq!(cfg.callback_port, NonZeroU16::new(3118));
        for port in ["0", "70000"] {
            let toml = format!("name = \"x\"\ncallback_port = {port}");
            assert!(toml::from_str::<McpServerConfig>(&toml).is_err(), "{port}");
        }
    }

    #[test]
    fn a_header_takes_its_value_from_a_name_and_never_holds_it() {
        let with = |value: &str| {
            let mut cfg = remote("url = \"https://a.test\"");
            cfg.headers.insert("Authorization".into(), value.into());
            cfg
        };
        let lookup = |name: &str| (name == "TOKEN").then(|| "hunter2".to_string());
        for (value, sent) in [
            ("Bearer ${TOKEN}", "Bearer hunter2"),
            ("${TOKEN}", "hunter2"),
        ] {
            let cfg = with(value);
            cfg.check().unwrap();
            let headers = cfg.resolve_headers(lookup).unwrap();
            assert_eq!(headers["authorization"], sent);
            assert!(!format!("{headers:?}").contains("hunter2"));
        }
        for written_out in [
            "Bearer hunter2",
            "hunter2",
            "hunter2 ${TOKEN}",
            "Bearer ${TOKEN}hunter2",
            "${hunter2-}",
            "${}",
        ] {
            let problem = with(written_out)
                .check()
                .expect_err(written_out)
                .to_string();
            assert!(problem.contains("tools.env") && !problem.contains("hunter2"));
        }
        let mut both = with("Bearer ${TOKEN}");
        both.env = vec!["KEY".into()];
        assert_eq!(both.variables(), ["KEY", "TOKEN"]);
        let error = with("Bearer ${OTHER}").resolve_headers(lookup).unwrap_err();
        assert_eq!(error.to_string(), "OTHER has no value");
    }

    #[test]
    fn tools_and_deny_tools_choose_what_is_offered() {
        let cfg =
            remote("command = \"npx\"\ntools = [\"get_*\", \"run\"]\ndeny_tools = [\"*_secret*\"]");
        for (name, offered) in [
            ("get_issue", true),
            ("get_", true),
            ("run", true),
            ("run_all", false),
            ("list", false),
            ("get_secret", false),
            ("get_a_secret_now", false),
        ] {
            assert_eq!(cfg.admits(name), offered, "{name}");
        }
        assert!(remote("command = \"npx\"").admits("anything"));
        assert!(!remote("command = \"npx\"\ntools = []").admits("anything"));
        assert!(
            fits("*a*b", "xaxb") && !fits("*a*b", "xaxbx") && fits("*é", "aé") && fits("a**", "a")
        );
    }
}
