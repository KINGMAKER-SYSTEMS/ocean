//! Daemon configuration loaded from `<config_dir>/ocean.toml`.
//!
//! This is the first real daemon-level config layer (until now the daemon read
//! only `OCEAN_BIND` from the environment). Its first content is the
//! `[[mcp.server]]` array — the list of MCP servers whose tools plug into the
//! agent via the capability registry.
//!
//! The file is **optional**: if it's absent or empty, the daemon runs with
//! built-in tools only (zero behaviour change from before this layer existed).
//! A present-but-malformed file is a hard error at startup — better to fail
//! loudly than silently ignore a misconfigured server.
//!
//! Secrets are never stored here. Each server lists the *names* of the env vars
//! it needs (`env = ["LINEAR_API_KEY"]`); the values are resolved from the
//! daemon's process environment (loaded from `tools.env`) at spawn time.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use anyhow::Context;
use ocean_hooks::HooksConfig;
use ocean_mcp::McpServerConfig;
use serde::{Deserialize, Serialize};

/// Top-level daemon config. Everything is optional so the file can grow one
/// section at a time.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct DaemonConfig {
    #[serde(default)]
    pub mcp: McpSection,
    #[serde(default)]
    pub hooks: HooksConfig,
    /// Named model *roles* (oh-my-pi-style indirection): a `[roles]` table
    /// mapping a symbolic role name to a concrete model alias. E.g.
    ///
    /// ```toml
    /// [roles]
    /// fast    = "deepseek/deepseek-v4-flash"
    /// deep    = "anthropic/claude-opus-4"
    /// advisor = "anthropic/claude-sonnet-4"
    /// ```
    ///
    /// A turn carrying `role = "fast"` (and no explicit `model_id`) is driven
    /// with the mapped alias. The special `advisor` role, when present, also
    /// activates the post-turn advisor observer. Absent/empty `[roles]` →
    /// behavior is 100% unchanged and the advisor is off (zero cost).
    #[serde(default)]
    pub roles: HashMap<String, String>,
    /// Total provider round ceilings in seconds, keyed by provider or by
    /// "provider/model". Exact routes take precedence over provider defaults.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub provider_round_timeout_secs: HashMap<String, NonZeroU32>,
    /// Retry overrides keyed by provider or "provider/model". Exact routes win.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub provider_retry: HashMap<String, ProviderRetryConfig>,
    /// The `[offshore]` table: dispatch agent work to a remote Ocean daemon
    /// (reachable over the tailnet) inside per-job git worktrees. Absent →
    /// the offshore tool family is not registered (zero behavior change).
    #[serde(default)]
    pub offshore: Option<OffshoreSection>,
    /// Opt-in ordered recipients for the permission-gated `web_search` tool.
    #[serde(default)]
    pub web_search: Option<WebSearchConfig>,
    /// Operator grants for importing named compatibility sources in a workspace.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub project_compatibility: Vec<ProjectCompatibility>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub project_mcp: Vec<ProjectMcpApproval>,
    /// The optional `[voice.stt]` table: additional speech-to-text upstreams
    /// (local whisper server, OpenAI-compatible endpoint) beyond xAI. Absent →
    /// today's pure-xAI behavior (zero change).
    #[serde(default)]
    pub voice: Option<VoiceSection>,
}

/// The `[voice]` table. Currently only `[voice.stt]` is defined.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceSection {
    #[serde(default)]
    pub stt: Option<VoiceSttConfig>,
}

/// `[voice.stt]`: ordered STT upstream selection plus the per-upstream
/// endpoints. `providers` lists which upstreams to try, in priority order
/// (`local` | `xai` | `openai`); omitted → local-first default chain, empty →
/// invalid. A custom Deserialize impl records whether the key was present so
/// [`VoiceSttConfig::validate`] can tell an omitted list from an empty one.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceSttConfig {
    /// Ordered upstream ids: `local`, `xai`, `openai`. Empty/absent → xAI.
    #[serde(default)]
    pub providers: Vec<String>,
    /// Base URL of a local OpenAI-compatible or whisper.cpp server
    /// (`http://127.0.0.1:8080`); the path is appended per `local_kind`.
    #[serde(default)]
    pub local_url: Option<String>,
    /// `openai` (default) → `{local_url}/v1/audio/transcriptions`;
    /// `whispercpp` → `{local_url}/inference`.
    #[serde(default)]
    pub local_kind: Option<String>,
    /// Model id sent to the local server (whisper.cpp servers often need none).
    #[serde(default)]
    pub local_model: Option<String>,
    /// Base URL of an OpenAI-compatible transcription endpoint
    /// (`{openai_url}/v1/audio/transcriptions`).
    #[serde(default)]
    pub openai_url: Option<String>,
    /// Model id for the OpenAI-compatible endpoint (e.g. `gpt-4o-transcribe`).
    #[serde(default)]
    pub openai_model: Option<String>,
    /// Serde bookkeeping: `true` iff the TOML contained an explicit
    /// `providers` key. Distinguishes an omitted list (gets the local-first
    /// default at validate time) from an explicitly empty one (rejected).
    #[serde(skip)]
    pub(crate) providers_was_omitted: bool,
}

impl<'de> Deserialize<'de> for VoiceSttConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            #[serde(default)]
            providers: Vec<String>,
            #[serde(default)]
            local_url: Option<String>,
            #[serde(default)]
            local_kind: Option<String>,
            #[serde(default)]
            local_model: Option<String>,
            #[serde(default)]
            openai_url: Option<String>,
            #[serde(default)]
            openai_model: Option<String>,
        }
        let raw = Raw::deserialize(deserializer)?;
        Ok(Self {
            providers_was_omitted: raw.providers.is_empty(),
            providers: raw.providers,
            local_url: raw.local_url,
            local_kind: raw.local_kind,
            local_model: raw.local_model,
            openai_url: raw.openai_url,
            openai_model: raw.openai_model,
        })
    }
}

impl VoiceSttConfig {
    /// Cross-field invariants for `[voice.stt]`, run at config load. An
    /// omitted `providers` list defaults to the local-first chain from
    /// #1752/#1769 (`["local", "xai"]` when a `local_url` is configured,
    /// otherwise `["xai"]`); an explicitly empty list stays an error.
    pub(crate) fn validate(&mut self) -> anyhow::Result<()> {
        if self.providers.is_empty() && !self.providers_was_omitted {
            let local = self
                .local_url
                .as_deref()
                .map(str::trim)
                .is_some_and(|url| !url.is_empty());
            self.providers = if local {
                vec!["local".into(), "xai".into()]
            } else {
                vec!["xai".into()]
            };
        }
        anyhow::ensure!(
            !self.providers.is_empty(),
            "[voice.stt] providers must be non-empty (omit the section entirely for xAI-only)"
        );
        for provider in &self.providers {
            match provider.as_str() {
                "local" => {
                    let url = self.local_url.as_deref().map(str::trim);
                    anyhow::ensure!(
                        url.is_some_and(|u| !u.is_empty()),
                        "[voice.stt] providers includes \"local\" but local_url is not set"
                    );
                    let kind = self.local_kind.as_deref().map(str::trim);
                    anyhow::ensure!(
                        kind.is_none_or(|k| k == "openai" || k == "whispercpp"),
                        "[voice.stt] local_kind must be \"openai\" or \"whispercpp\""
                    );
                    // The default local kind is OpenAI-compatible, and those
                    // servers (Speaches, faster-whisper's OpenAI shim, …)
                    // require a model id per request; whisper.cpp servers load
                    // their own, so the model stays optional there.
                    if kind.is_none_or(|k| k == "openai") {
                        anyhow::ensure!(
                            self.local_model
                                .as_deref()
                                .map(str::trim)
                                .is_some_and(|m| !m.is_empty()),
                            "[voice.stt] local openai-compatible kind requires a nonblank local_model"
                        );
                    }
                }
                "xai" => {}
                "openai" => {
                    let url = self.openai_url.as_deref().map(str::trim);
                    anyhow::ensure!(
                        url.is_some_and(|u| !u.is_empty()),
                        "[voice.stt] providers includes \"openai\" but openai_url is not set"
                    );
                }
                other => {
                    anyhow::bail!(
                        "[voice.stt] unknown provider `{other}` (use local | xai | openai)"
                    );
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderRetryConfig {
    pub max_attempts: Option<u64>,
    pub base_backoff_ms: Option<u64>,
    pub max_backoff_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectCompatibility {
    pub root: PathBuf,
    pub sources: Vec<ProjectSource>,
}

/// Operator-owned launch approval, bound to an existing project source grant.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectMcpApproval {
    pub root: PathBuf,
    pub source: ProjectSource,
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Exact variable names to read from Ocean's operator-owned tools.env.
    #[serde(default)]
    pub credential_env: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectSource {
    Codex,
    Claude,
    #[serde(rename = "opencode")]
    Opencode,
}

impl ProjectSource {
    /// Compatibility spelling for existing command and daemon consumers.
    #[allow(non_upper_case_globals)]
    pub const OpenCode: Self = Self::Opencode;
}

impl DaemonConfig {
    /// Resolve a named role to its configured model alias. `None` when the role
    /// isn't present in `[roles]` (caller falls back to default model behavior).
    pub fn role_model(&self, role: &str) -> Option<&str> {
        self.roles.get(role).map(String::as_str)
    }

    /// The configured `advisor` role's model alias, if any. `Some` iff an
    /// `advisor` entry is present in `[roles]` — the single switch that turns the
    /// post-turn advisor observer on.
    pub fn advisor_model(&self) -> Option<&str> {
        self.role_model("advisor")
    }
}

/// The `[mcp]` table, holding the `[[mcp.server]]` array.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct McpSection {
    #[serde(default)]
    pub server: Vec<McpServerConfig>,
}

const MAX_SEARCH_PROVIDERS: usize = 3;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WebSearchConfig {
    pub providers: Vec<SearchProviderConfig>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SearchProviderConfig {
    pub name: String,
    pub adapter: SearchAdapter,
    pub server: String,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchAdapter {
    BraveMcp,
}

/// The `[offshore]` table: the remote Ocean daemon the offshore tool family
/// dispatches to, and the ssh path used to provision its git worktrees.
///
/// ```toml
/// [offshore]
/// remote_url = "http://100.90.205.60:4780"
/// ssh_host   = "smathdaddy@100.90.205.60"
/// # ssh_bin           = "/usr/bin/ssh"   (default)
/// # remote_root       = "offshore"       (default; dir under the remote $HOME)
/// # turn_timeout_secs = 900              (default; dispatch is synchronous)
/// # enabled           = true             (default)
/// ```
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OffshoreSection {
    /// Base URL of the remote daemon, e.g. `http://100.90.205.60:4780`.
    pub remote_url: String,
    /// ssh destination of the remote box, e.g. `smathdaddy@100.90.205.60`.
    pub ssh_host: String,
    /// ssh binary. `None` → `/usr/bin/ssh`.
    #[serde(default)]
    pub ssh_bin: Option<String>,
    /// Directory under the remote `$HOME` holding `mirrors/` and `jobs/`.
    /// `None` → `offshore`.
    #[serde(default)]
    pub remote_root: Option<String>,
    /// Deadline (seconds) for one synchronous dispatch turn — the remote
    /// daemon's `POST /v1/agent/turns` responds only when the turn finishes.
    /// `None` → 900.
    #[serde(default)]
    pub turn_timeout_secs: Option<u64>,
    /// Kill switch: a present-but-disabled table registers nothing.
    #[serde(default = "default_offshore_enabled")]
    pub enabled: bool,
}

fn default_offshore_enabled() -> bool {
    true
}

impl OffshoreSection {
    /// The ssh binary to run, default applied.
    pub fn ssh_bin(&self) -> &str {
        self.ssh_bin.as_deref().unwrap_or("/usr/bin/ssh")
    }

    /// The remote root under `$HOME`, default applied.
    pub fn remote_root(&self) -> &str {
        self.remote_root.as_deref().unwrap_or("offshore")
    }

    /// The synchronous-dispatch deadline in seconds, default applied.
    pub fn turn_timeout_secs(&self) -> u64 {
        self.turn_timeout_secs.unwrap_or(900)
    }

    fn validate(&self) -> anyhow::Result<()> {
        if !(self.remote_url.starts_with("http://") || self.remote_url.starts_with("https://")) {
            anyhow::bail!(
                "[offshore] remote_url must be an http(s) URL, got `{}`",
                self.remote_url
            );
        }
        if self.ssh_host.trim().is_empty() {
            anyhow::bail!("[offshore] ssh_host must not be empty");
        }
        Ok(())
    }
}

impl DaemonConfig {
    /// Load `<config_dir>/ocean.toml`. Missing file → default (built-ins only).
    /// Present-but-unparseable → error.
    pub fn load(config_dir: &Path) -> anyhow::Result<Self> {
        let path = config_dir.join("ocean.toml");
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tracing::debug!(path = %path.display(), "no ocean.toml; built-in tools only");
                return Ok(Self::default());
            }
            Err(e) => {
                return Err(e).with_context(|| format!("read {}", path.display()));
            }
        };
        let cfg: DaemonConfig =
            toml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        cfg.validate()
            .with_context(|| format!("invalid {}", path.display()))?;
        tracing::debug!(
            path = %path.display(),
            mcp_servers = cfg.mcp.server.len(),
            stop_hooks = cfg.hooks.count_for(ocean_hooks::HookEvent::Stop),
            offshore = cfg.offshore.as_ref().is_some_and(|o| o.enabled),
            "loaded daemon config"
        );
        Ok(cfg)
    }

    /// Validate cross-field invariants the type system can't express. Run at
    /// load so a misconfiguration surfaces here — where the operator can act on
    /// it — instead of silently as a confusing per-tool "duplicate" warning at
    /// runtime, or an ambiguous namespaced tool name.
    fn validate(&self) -> anyhow::Result<()> {
        let mut roots = HashSet::new();
        for grant in &self.project_compatibility {
            let root = &grant.root;
            anyhow::ensure!(
                root.is_absolute(),
                "[[project_compatibility]] root must be absolute: {root:?}"
            );
            let canonical = root
                .canonicalize()
                .with_context(|| format!("resolve [[project_compatibility]] root {root:?}"))?;
            anyhow::ensure!(
                root.as_os_str() == canonical.as_os_str() && canonical.is_dir(),
                "[[project_compatibility]] root must name a canonical directory: {root:?} (resolved to {canonical:?})"
            );
            anyhow::ensure!(
                roots.insert(root),
                "duplicate [[project_compatibility]] root {root:?}"
            );
            anyhow::ensure!(
                !grant.sources.is_empty(),
                "[[project_compatibility]] sources must be nonempty for {root:?}"
            );
            let mut sources = HashSet::new();
            for source in &grant.sources {
                anyhow::ensure!(
                    sources.insert(source),
                    "duplicate [[project_compatibility]] source {source:?} for {root:?}"
                );
            }
        }
        crate::project_mcp::validate_approvals(self)?;
        if let Some(voice) = &mut self.voice {
            if let Some(stt) = &mut voice.stt {
                stt.validate()?;
            }
        }
        let mut seen = HashSet::new();
        for s in &self.mcp.server {
            // Server names namespace tools as `mcp__<name>__<tool>`. Two servers
            // with the same name would collide and silently drop one's tools.
            if !seen.insert(s.name.as_str()) {
                anyhow::bail!("duplicate [[mcp.server]] name `{}`", s.name);
            }
            // The `__` separator and non-identifier chars would make the
            // namespaced name ambiguous (e.g. a server `a__b` tool `c` vs server
            // `a` tool `b__c` both render to `mcp__a__b__c`). Restrict names to a
            // safe charset.
            if s.name.is_empty()
                || s.name.contains("__")
                || !s
                    .name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-')
            {
                anyhow::bail!(
                    "invalid [[mcp.server]] name `{}`: use only ASCII letters, digits, and `-` (no `__`)",
                    s.name
                );
            }
        }
        if let Some(search) = &self.web_search {
            if !(1..=MAX_SEARCH_PROVIDERS).contains(&search.providers.len()) {
                anyhow::bail!("[web_search] requires 1 to {MAX_SEARCH_PROVIDERS} providers");
            }
            let mut names = HashSet::new();
            let mut servers = HashSet::new();
            for provider in &search.providers {
                if !valid_search_name(&provider.name) || !valid_search_name(&provider.server) {
                    anyhow::bail!("[web_search] provider and server names must be 1–64 ASCII letters, digits or hyphens");
                }
                if !names.insert(&provider.name) || !servers.insert(&provider.server) {
                    anyhow::bail!("[web_search] provider and server names must each be unique");
                }
                let usable = self.mcp.server.iter().any(|server| {
                    server.name == provider.server
                        && server.enabled
                        && server
                            .command
                            .as_ref()
                            .is_some_and(|cmd| !cmd.trim().is_empty())
                });
                if !usable {
                    anyhow::bail!("[web_search] provider `{}` requires an enabled, configured MCP server `{}`", provider.name, provider.server);
                }
            }
        }
        if let Some(offshore) = &self.offshore {
            offshore.validate()?;
        }
        self.hooks.validate()?;
        Ok(())
    }
}

pub(crate) fn valid_search_name(name: &str) -> bool {
    (1..=64).contains(&name.len()) && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_search_name_enforces_length_and_charset() {
        assert!(!valid_search_name(""));
        assert!(valid_search_name("brave"));
        assert!(valid_search_name("my-search-2"));
        assert!(valid_search_name(&"a".repeat(64)));
        assert!(!valid_search_name(&"a".repeat(65)));
        for bad in ["a_b", "a b", "a.b", "é"] {
            assert!(!valid_search_name(bad), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn provider_round_timeout_config_requires_positive_seconds() {
        let cfg: DaemonConfig =
            toml::from_str("[provider_round_timeout_secs]\nglm = 900\n'glm/glm-5.4' = 2400")
                .unwrap();
        assert_eq!(cfg.provider_round_timeout_secs["glm"].get(), 900);
        assert_eq!(cfg.provider_round_timeout_secs["glm/glm-5.4"].get(), 2400);
        assert!(toml::from_str::<DaemonConfig>("[provider_round_timeout_secs]\nglm = 0").is_err());
    }

    #[test]
    fn provider_retry_config_parses_partial_overrides_and_rejects_invalid_values() {
        let cfg: DaemonConfig = toml::from_str(
            "[provider_retry]\nglm = { max_attempts = 8 }\n'glm/glm-5.4' = { base_backoff_ms = 2000, max_backoff_ms = 30000 }",
        )
        .unwrap();
        assert_eq!(cfg.provider_retry["glm"].max_attempts, Some(8));
        assert_eq!(
            cfg.provider_retry["glm/glm-5.4"].base_backoff_ms,
            Some(2000)
        );
        assert!(toml::from_str::<DaemonConfig>(
            "[provider_retry]\nglm = { max_attempts = 'many' }"
        )
        .is_err());
        assert!(toml::from_str::<DaemonConfig>("[provider_retry]\nglm = { unknown = 1 }").is_err());
    }

    #[test]
    fn opencode_project_source_keeps_its_wire_name() {
        let grant: ProjectCompatibility =
            toml::from_str("root = '/project'\nsources = ['opencode']").unwrap();
        assert_eq!(grant.sources, vec![ProjectSource::OpenCode]);
        let encoded = toml::to_string(&grant).unwrap();
        assert!(encoded.contains("\"opencode\""));
        assert!(!encoded.contains("open_code"));
    }

    #[test]
    fn voice_stt_section_absent_yields_none_and_defaults() {
        let cfg: DaemonConfig = toml::from_str("mcp = { server = [] }").unwrap();
        assert!(cfg.voice.is_none());
        assert!(cfg.web_search.is_none());
    }

    #[test]
    fn voice_stt_section_parses_all_fields() {
        let cfg: DaemonConfig = toml::from_str(
            r#"
            [voice.stt]
            providers = ["local", "openai", "xai"]
            local_url = "http://127.0.0.1:8080"
            local_kind = "whispercpp"
            local_model = "large-v3"
            openai_url = "https://api.openai.com"
            openai_model = "gpt-4o-transcribe"
        "#,
        )
        .unwrap();
        let stt = cfg.voice.as_ref().unwrap().stt.as_ref().unwrap();
        assert_eq!(stt.providers, vec!["local", "openai", "xai"]);
        assert_eq!(stt.local_url.as_deref(), Some("http://127.0.0.1:8080"));
        assert_eq!(stt.local_kind.as_deref(), Some("whispercpp"));
        assert_eq!(stt.local_model.as_deref(), Some("large-v3"));
        assert_eq!(stt.openai_url.as_deref(), Some("https://api.openai.com"));
        assert_eq!(stt.openai_model.as_deref(), Some("gpt-4o-transcribe"));
        cfg.validate().unwrap();
    }

    #[test]
    fn voice_stt_section_rejects_unknown_fields_and_providers() {
        // Unknown key inside [voice.stt] → deny_unknown_fields error.
        assert!(
            toml::from_str::<DaemonConfig>("[voice.stt]\nproviders = [\"xai\"]\nbogus = 1")
                .is_err()
        );
        let cfg: DaemonConfig = toml::from_str("[voice.stt]\nproviders = [\"groq\"]").unwrap();
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("unknown provider"), "got: {err}");
    }

    #[test]
    fn voice_stt_section_requires_url_for_selected_providers() {
        // local without local_url
        let cfg: DaemonConfig = toml::from_str("[voice.stt]\nproviders = [\"local\"]").unwrap();
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("local_url"), "got: {err}");

        // openai without openai_url
        let cfg: DaemonConfig = toml::from_str("[voice.stt]\nproviders = [\"openai\"]").unwrap();
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("openai_url"), "got: {err}");

        // xai-only section is fine with no URLs.
        let cfg: DaemonConfig = toml::from_str("[voice.stt]\nproviders = [\"xai\"]").unwrap();
        cfg.validate().unwrap();

        // The local-openai default kind requires a nonblank `local_model`
        // (Speaches and other OpenAI-compatible servers reject model-less
        // requests); whisper.cpp keeps the model optional.
        let cfg: DaemonConfig = toml::from_str(
            "[voice.stt]\nproviders = [\"local\"]\nlocal_url = \"http://127.0.0.1:8080\"",
        )
        .unwrap();
        assert!(cfg.validate().is_err());
        let cfg: DaemonConfig = toml::from_str(
            "[voice.stt]\nproviders = [\"local\"]\nlocal_url = \"http://127.0.0.1:8080\"\nlocal_model = \" \"",
        )
        .unwrap();
        assert!(cfg.validate().is_err());
        let cfg: DaemonConfig = toml::from_str(
            "[voice.stt]\nproviders = [\"local\"]\nlocal_url = \"http://127.0.0.1:8080\"\nlocal_model = \"large-v3\"",
        )
        .unwrap();
        cfg.validate().unwrap();
        // whisper.cpp servers load their own model: `local_model` stays
        // optional for that kind.
        let cfg: DaemonConfig = toml::from_str(
            "[voice.stt]\nproviders = [\"local\"]\nlocal_url = \"http://127.0.0.1:8080\"\nlocal_kind = \"whispercpp\"",
        )
        .unwrap();
        cfg.validate().unwrap();
    }

    #[test]
    fn voice_stt_section_rejects_empty_providers() {
        let cfg: DaemonConfig = toml::from_str("[voice.stt]\nproviders = []").unwrap();
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("must be non-empty"), "got: {err}");
    }

    /// Omitted `providers` gets the local-first default from #1752/#1769:
    /// `["local", "xai"]` when a local URL is configured, else `["xai"]`.
    /// An explicitly empty `providers = []` stays a validation error.
    #[test]
    fn voice_stt_section_defaults_providers_when_omitted() {
        let cfg: DaemonConfig = toml::from_str(
            "[voice.stt]\nlocal_url = \"http://127.0.0.1:8080\"\nlocal_kind = \"whispercpp\"",
        )
        .unwrap();
        let stt = cfg.voice.as_ref().unwrap().stt.as_ref().unwrap();
        assert_eq!(stt.providers, Vec::<String>::new(), "parse leaves it empty");
        cfg.validate().unwrap();
        assert_eq!(stt.providers, vec!["local", "xai"]);

        // No local URL → xAI only (today's pure-xAI behavior, unchanged).
        let cfg: DaemonConfig =
            toml::from_str("[voice.stt]\nopenai_url = \"https://api.openai.com\"").unwrap();
        let stt = cfg.voice.as_ref().unwrap().stt.as_ref().unwrap();
        cfg.validate().unwrap();
        assert_eq!(stt.providers, vec!["xai"]);

        // Explicit empty list remains rejected — the operator asked for no
        // upstream, which cannot be honored.
        let cfg: DaemonConfig = toml::from_str("[voice.stt]\nproviders = []").unwrap();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn missing_config_is_default_builtins_only() {
        let dir = std::env::temp_dir().join(format!("ocean-cfg-none-{}", uuid::Uuid::new_v4()));
        let cfg = DaemonConfig::load(&dir).unwrap();
        assert!(cfg.mcp.server.is_empty());
        assert!(cfg.web_search.is_none());
    }

    #[test]
    fn web_search_configuration_resolves_named_instances_in_order() {
        let cfg: DaemonConfig = toml::from_str(
            r#"
            [[mcp.server]]
            name = "first"
            command = "fixture"

            [[mcp.server]]
            name = "second"
            command = "fixture"

            [[web_search.providers]]
            name = "primary"
            adapter = "brave_mcp"
            server = "second"

            [[web_search.providers]]
            name = "backup"
            adapter = "brave_mcp"
            server = "first"
        "#,
        )
        .unwrap();
        cfg.validate().unwrap();
        let providers = cfg.web_search.unwrap().providers;
        assert_eq!(providers[0].server, "second");
        assert_eq!(providers[1].server, "first");
        assert!(matches!(providers[1].adapter, SearchAdapter::BraveMcp));
    }

    #[test]
    fn web_search_configuration_rejects_unbound_or_ambiguous_recipients() {
        let cfg: DaemonConfig = toml::from_str(
            r#"
            [[mcp.server]]
            name = "brave"
            command = "fixture"

            [[web_search.providers]]
            name = "primary"
            adapter = "brave_mcp"
            server = "brave"
        "#,
        )
        .unwrap();

        for (edit, expected) in [
            ("empty", "1 to 3 providers"),
            ("too many", "1 to 3 providers"),
            ("duplicate name", "unique"),
            ("duplicate server", "unique"),
            ("missing server", "enabled, configured MCP server"),
            ("disabled server", "enabled, configured MCP server"),
            ("missing command", "enabled, configured MCP server"),
            ("bad name", "ASCII letters"),
        ] {
            let mut cfg = cfg.clone();
            let providers = &mut cfg.web_search.as_mut().unwrap().providers;
            match edit {
                "empty" => providers.clear(),
                "too many" => providers.resize(4, providers[0].clone()),
                "duplicate name" => providers.push(SearchProviderConfig {
                    server: "another".into(),
                    ..providers[0].clone()
                }),
                "duplicate server" => providers.push(SearchProviderConfig {
                    name: "backup".into(),
                    ..providers[0].clone()
                }),
                "missing server" => providers[0].server = "unknown".into(),
                "disabled server" => cfg.mcp.server[0].enabled = false,
                "missing command" => cfg.mcp.server[0].command = None,
                "bad name" => providers[0].name = "two words".into(),
                _ => unreachable!(),
            }
            let error = cfg.validate().unwrap_err();
            assert!(error.to_string().contains(expected), "{edit}: {error}");
        }

        let invalid = r#"
            [[web_search.providers]]
            name = "primary"
            adapter = "automatic"
            server = "brave"
        "#;
        assert!(toml::from_str::<DaemonConfig>(invalid).is_err());
    }

    #[test]
    fn loads_mcp_servers_from_ocean_toml() {
        let dir = std::env::temp_dir().join(format!("ocean-cfg-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("ocean.toml"),
            r#"
            [[mcp.server]]
            name = "brave"
            command = "npx"
            args = ["-y", "@modelcontextprotocol/server-brave-search"]
            env = ["BRAVE_API_KEY"]

            [[hooks.Stop]]
            command = "/tmp/stop-hook.sh"
            timeout_secs = 9
            "#,
        )
        .unwrap();
        let cfg = DaemonConfig::load(&dir).unwrap();
        assert_eq!(cfg.mcp.server.len(), 1);
        assert_eq!(cfg.mcp.server[0].name, "brave");
        assert_eq!(cfg.mcp.server[0].env, vec!["BRAVE_API_KEY".to_string()]);
        assert_eq!(cfg.hooks.stop.len(), 1);
        assert_eq!(cfg.hooks.stop[0].command, "/tmp/stop-hook.sh");
        assert_eq!(cfg.hooks.stop[0].timeout_secs, 9);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn roles_table_resolves_known_and_unknown() {
        let dir = std::env::temp_dir().join(format!("ocean-cfg-roles-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("ocean.toml"),
            r#"
            [roles]
            fast = "deepseek/deepseek-chat"
            advisor = "anthropic/claude-sonnet-4"
            "#,
        )
        .unwrap();
        let cfg = DaemonConfig::load(&dir).unwrap();
        // Known role → its alias.
        assert_eq!(cfg.role_model("fast"), Some("deepseek/deepseek-chat"));
        // Unknown role → None (caller falls back to default model).
        assert_eq!(cfg.role_model("nope"), None);
        // The advisor switch is derived from the same table.
        assert_eq!(cfg.advisor_model(), Some("anthropic/claude-sonnet-4"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn no_roles_table_means_no_advisor() {
        let cfg = DaemonConfig::default();
        assert_eq!(cfg.role_model("fast"), None);
        assert_eq!(cfg.advisor_model(), None);
    }

    #[test]
    fn loads_offshore_section_with_defaults_applied() {
        let dir = std::env::temp_dir().join(format!("ocean-cfg-off-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("ocean.toml"),
            r#"
            [offshore]
            remote_url = "http://100.90.205.60:4780"
            ssh_host = "smathdaddy@100.90.205.60"
            "#,
        )
        .unwrap();
        let cfg = DaemonConfig::load(&dir).unwrap();
        let offshore = cfg.offshore.expect("offshore section present");
        assert_eq!(offshore.remote_url, "http://100.90.205.60:4780");
        assert_eq!(offshore.ssh_host, "smathdaddy@100.90.205.60");
        // Defaults, applied through the accessors.
        assert_eq!(offshore.ssh_bin(), "/usr/bin/ssh");
        assert_eq!(offshore.remote_root(), "offshore");
        assert_eq!(offshore.turn_timeout_secs(), 900);
        assert!(offshore.enabled, "present table defaults to enabled");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn loads_offshore_section_with_every_field_set() {
        let dir = std::env::temp_dir().join(format!("ocean-cfg-off2-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("ocean.toml"),
            r#"
            [offshore]
            remote_url = "https://tide-net:4780"
            ssh_host = "me@tide-net"
            ssh_bin = "/opt/homebrew/bin/ssh"
            remote_root = "jobs-root"
            turn_timeout_secs = 1200
            enabled = false
            "#,
        )
        .unwrap();
        let cfg = DaemonConfig::load(&dir).unwrap();
        let offshore = cfg.offshore.expect("offshore section present");
        assert_eq!(offshore.ssh_bin(), "/opt/homebrew/bin/ssh");
        assert_eq!(offshore.remote_root(), "jobs-root");
        assert_eq!(offshore.turn_timeout_secs(), 1200);
        assert!(!offshore.enabled);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn absent_offshore_table_is_none() {
        let cfg = DaemonConfig::default();
        assert!(cfg.offshore.is_none());
    }

    #[test]
    fn offshore_with_a_non_http_url_is_an_error() {
        let dir = std::env::temp_dir().join(format!("ocean-cfg-off3-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("ocean.toml"),
            r#"
            [offshore]
            remote_url = "tide-net:4780"
            ssh_host = "me@tide-net"
            "#,
        )
        .unwrap();
        let err = DaemonConfig::load(&dir).unwrap_err();
        assert!(format!("{err:#}").contains("remote_url"), "{err:#}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn offshore_with_an_empty_ssh_host_is_an_error() {
        let dir = std::env::temp_dir().join(format!("ocean-cfg-off4-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("ocean.toml"),
            r#"
            [offshore]
            remote_url = "http://tide-net:4780"
            ssh_host = "  "
            "#,
        )
        .unwrap();
        let err = DaemonConfig::load(&dir).unwrap_err();
        assert!(format!("{err:#}").contains("ssh_host"), "{err:#}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn malformed_config_is_an_error() {
        let dir = std::env::temp_dir().join(format!("ocean-cfg-bad-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ocean.toml"), "this is = not valid = toml [[[").unwrap();
        assert!(DaemonConfig::load(&dir).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
