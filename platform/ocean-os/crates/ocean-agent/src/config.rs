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
    #[serde(default)]
    pub voice: Option<VoiceSection>,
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
    /// activates the post-turn advisor observer. The special `voice` role is the
    /// default for spoken turns and call answers that pick no model themselves.
    /// Absent/empty `[roles]` →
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
    /// The `[browser]` table: where sessions' browsers come from. Absent →
    /// local, one shared visible Chrome on the persistent profile.
    #[serde(default, skip_serializing_if = "BrowserSection::is_default")]
    pub browser: BrowserSection,
    /// Opt-in ordered recipients for the permission-gated `web_search` tool.
    #[serde(default)]
    pub web_search: Option<WebSearchConfig>,
    /// Operator grants for importing named compatibility sources in a workspace.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub project_compatibility: Vec<ProjectCompatibility>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub project_mcp: Vec<ProjectMcpApproval>,
    /// More folders for the bash tool's delete guard to protect.
    #[serde(default, skip_serializing_if = "DeleteGuardSection::is_default")]
    pub delete_guard: DeleteGuardSection,
}

/// The `[delete_guard]` table. Both lists can only add protection.
///
/// ```toml
/// [delete_guard]
/// protect = ["~/important"]      # nothing inside can be deleted
/// keep_children = ["~/projects"] # each item directly inside is kept
/// ```
///
/// Reading it never fails. A mistake here must not switch off the rest of the
/// guard or of `ocean.toml`, so invalid entries are left out and described in
/// `problems`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(from = "toml::Value")]
pub struct DeleteGuardSection {
    /// Absolute paths, or paths that start with `~/`.
    pub protect: Vec<String>,
    pub keep_children: Vec<String>,
    /// What was wrong, without paths: `GET /health` shows it.
    #[serde(skip)]
    pub problems: Vec<String>,
}

impl From<toml::Value> for DeleteGuardSection {
    fn from(value: toml::Value) -> Self {
        let mut section = Self::default();
        let toml::Value::Table(table) = value else {
            section.problems.push("delete_guard is not a table".into());
            return section;
        };
        for (key, value) in table {
            let paths = match key.as_str() {
                "protect" => &mut section.protect,
                "keep_children" => &mut section.keep_children,
                _ => {
                    let problem = "delete_guard has a setting other than protect and keep_children";
                    section.problems.push(problem.into());
                    continue;
                }
            };
            let toml::Value::Array(entries) = value else {
                section
                    .problems
                    .push(format!("delete_guard.{key} is not a list"));
                continue;
            };
            for (index, entry) in entries.into_iter().enumerate() {
                match entry {
                    toml::Value::String(path)
                        if Path::new(&path).is_absolute() || path.starts_with("~/") =>
                    {
                        paths.push(path);
                    }
                    _ => section.problems.push(format!(
                        "delete_guard.{key} entry {} is not an absolute or ~/ path",
                        index + 1
                    )),
                }
            }
        }
        section
    }
}

impl DeleteGuardSection {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Read only this table from `<config_dir>/ocean.toml`, so a mistake in
    /// another section cannot take these folders' protection away.
    pub fn load(config_dir: &Path) -> Self {
        let table = match std::fs::read_to_string(config_dir.join("ocean.toml")) {
            Ok(text) => text.parse::<toml::Table>().ok(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(_) => None,
        };
        match table {
            Some(mut table) => table
                .remove("delete_guard")
                .map(Self::from)
                .unwrap_or_default(),
            None => Self {
                problems: vec![
                    "ocean.toml could not be read, so only the built-in folders are protected"
                        .into(),
                ],
                ..Self::default()
            },
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceSection {
    #[serde(default)]
    pub stt: Option<VoiceSttConfig>,
    /// Who speaks `POST /v1/voice/tts` replies. Absent → xAI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tts: Option<VoiceTtsConfig>,
}

/// The `[voice.tts]` table: the ordered providers that read replies aloud.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceTtsConfig {
    /// `local` and/or `xai`, tried in order. Omitted → `local` then `xai` when
    /// `local_url` is set, else `xai`. Use `["local"]` to keep reply text on
    /// your own machines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub providers: Option<Vec<String>>,
    /// Base URL of a server that answers the OpenAI-style
    /// `POST /v1/audio/speech` (Kokoro-FastAPI, speaches, Piper wrappers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_voice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_model: Option<String>,
}

impl VoiceTtsConfig {
    pub fn effective_providers(&self) -> Vec<&str> {
        match (&self.providers, &self.local_url) {
            (Some(providers), _) => providers.iter().map(String::as_str).collect(),
            (None, Some(_)) => vec!["local", "xai"],
            (None, None) => vec!["xai"],
        }
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        let providers = self.effective_providers();
        anyhow::ensure!(
            !providers.is_empty(),
            "[voice.tts] providers must not be empty"
        );
        for p in &providers {
            anyhow::ensure!(
                ["local", "xai"].contains(p),
                "unknown [voice.tts] provider `{p}`"
            );
        }
        if providers.contains(&"local") {
            anyhow::ensure!(
                self.local_url.as_deref().is_some_and(is_http_base_url),
                "[voice.tts] local_url must be an absolute HTTP(S) URL with a host"
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceSttConfig {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<String>,
    #[serde(skip)]
    providers_present: bool,
    #[serde(default)]
    pub local_url: Option<String>,
    #[serde(default = "default_local_kind")]
    pub local_kind: String,
    #[serde(default)]
    pub local_model: Option<String>,
    #[serde(default)]
    pub openai_url: Option<String>,
    #[serde(default)]
    pub openai_model: Option<String>,
}

fn default_local_kind() -> String {
    "openai".to_owned()
}

impl<'de> Deserialize<'de> for VoiceSttConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Fields {
            #[serde(default)]
            providers: Option<Vec<String>>,
            #[serde(default)]
            local_url: Option<String>,
            #[serde(default = "default_local_kind")]
            local_kind: String,
            #[serde(default)]
            local_model: Option<String>,
            #[serde(default)]
            openai_url: Option<String>,
            #[serde(default)]
            openai_model: Option<String>,
        }
        let f = Fields::deserialize(deserializer)?;
        Ok(Self {
            providers: f.providers.clone().unwrap_or_default(),
            providers_present: f.providers.is_some(),
            local_url: f.local_url,
            local_kind: f.local_kind,
            local_model: f.local_model,
            openai_url: f.openai_url,
            openai_model: f.openai_model,
        })
    }
}

fn is_http_base_url(value: &str) -> bool {
    reqwest::Url::parse(value)
        .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
}

impl VoiceSttConfig {
    fn providers_present(&self) -> bool {
        self.providers_present || !self.providers.is_empty()
    }

    pub fn effective_providers(&self) -> Vec<&str> {
        if !self.providers_present() {
            if self.local_url.is_some() {
                vec!["local", "xai"]
            } else {
                vec!["xai"]
            }
        } else {
            self.providers.iter().map(String::as_str).collect()
        }
    }
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.providers_present() || !self.providers.is_empty(),
            "[voice.stt] providers must not be empty"
        );
        for p in &self.providers {
            anyhow::ensure!(
                ["local", "xai", "openai"].contains(&p.as_str()),
                "unknown [voice.stt] provider `{p}`"
            );
        }
        anyhow::ensure!(
            ["openai", "whispercpp"].contains(&self.local_kind.as_str()),
            "unknown [voice.stt] local_kind `{}`",
            self.local_kind
        );
        let providers = self.effective_providers();
        if providers.contains(&"local") {
            anyhow::ensure!(
                self.local_url.as_deref().is_some_and(is_http_base_url),
                "[voice.stt] local_url must be an absolute HTTP(S) URL with a host"
            );
        }
        if providers.contains(&"openai") {
            anyhow::ensure!(
                self.openai_url.as_deref().is_some_and(is_http_base_url),
                "[voice.stt] openai_url must be an absolute HTTP(S) URL with a host"
            );
            anyhow::ensure!(
                self.openai_model.as_deref().is_some_and(|s| !s.is_empty()),
                "[voice.stt] openai_model required for openai provider"
            );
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

/// Where a session's browser runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserBackend {
    /// A private headless Chrome on this machine.
    #[default]
    Local,
    /// A browser computer leased from the browser pool at `pool_url`.
    Remote,
}

/// How the local backend hands out browsers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserLocalMode {
    /// One visible Chrome on the persistent `chrome-profile`, shared by every
    /// session. The default: logins persist and the screencast and side panel
    /// keep working.
    #[default]
    Shared,
    /// A private headless Chrome per session on a temp profile.
    PerSession,
}

/// The `[browser]` table: where sessions' browsers come from.
///
/// ```toml
/// [browser]
/// # backend        = "local"   (default) or "remote"
/// # local_mode     = "shared"  (default) or "per_session" (local only; remote is always per session)
/// # pool_url       = "http://pool-host:8765"   (required for "remote")
/// # fallback_local = false     (remote only: use a local browser if the pool fails)
/// # headful        = false     (per_session only: open a visible window)
/// # seed_profile   = "/path"   (profile copied into each session's browser)
/// # max_sessions   = 4         (sessions that may hold a browser at once)
/// # idle_secs      = 900       (close a browser unused this long)
/// # release_after_turn_secs = 300  (per-session browsers: close this long after the session's last turn finished)
/// # takeover_ttl_secs = 120    (remote only: an operator takeover ends this long after its last refresh)
/// # phones         = false     (remote only: offer the phone_* tools; the pool must run a phone runtime)
/// ```
///
/// The pool bearer token is not configured here: it comes from the
/// `browser-pool` block of the auth file or `OCEAN_BROWSER_POOL_TOKEN`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserSection {
    #[serde(default)]
    pub backend: BrowserBackend,
    #[serde(default)]
    pub local_mode: BrowserLocalMode,
    #[serde(default)]
    pub pool_url: Option<String>,
    #[serde(default)]
    pub fallback_local: bool,
    #[serde(default)]
    pub headful: bool,
    #[serde(default)]
    pub seed_profile: Option<PathBuf>,
    #[serde(default = "default_browser_max_sessions")]
    pub max_sessions: usize,
    #[serde(default = "default_browser_idle_secs")]
    pub idle_secs: u64,
    /// Seconds after a session's last turn finished before its per-session
    /// browser is closed and its pool lease given back, unless a new turn
    /// starts first. Unused in shared mode.
    #[serde(default = "default_browser_release_after_turn_secs")]
    pub release_after_turn_secs: u64,
    /// Seconds one operator takeover of a leased browser lasts unless the
    /// operator's client refreshes it.
    #[serde(default = "default_browser_takeover_ttl_secs")]
    pub takeover_ttl_secs: u64,
    /// Offer the `phone_*` tools: each session may lease a phone from the
    /// pool. Remote backend only.
    #[serde(default)]
    pub phones: bool,
}

fn default_browser_release_after_turn_secs() -> u64 {
    300
}

fn default_browser_takeover_ttl_secs() -> u64 {
    120
}

fn default_browser_max_sessions() -> usize {
    4
}

fn default_browser_idle_secs() -> u64 {
    900
}

impl Default for BrowserSection {
    fn default() -> Self {
        Self {
            backend: BrowserBackend::Local,
            local_mode: BrowserLocalMode::Shared,
            pool_url: None,
            fallback_local: false,
            headful: false,
            seed_profile: None,
            max_sessions: default_browser_max_sessions(),
            idle_secs: default_browser_idle_secs(),
            release_after_turn_secs: default_browser_release_after_turn_secs(),
            takeover_ttl_secs: default_browser_takeover_ttl_secs(),
            phones: false,
        }
    }
}

impl BrowserSection {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    fn validate(&self) -> anyhow::Result<()> {
        if self.max_sessions == 0 {
            anyhow::bail!("[browser] max_sessions must be at least 1");
        }
        if self.idle_secs == 0 {
            anyhow::bail!("[browser] idle_secs must be at least 1");
        }
        if self.release_after_turn_secs == 0 {
            anyhow::bail!("[browser] release_after_turn_secs must be at least 1");
        }
        if self.takeover_ttl_secs == 0 {
            anyhow::bail!("[browser] takeover_ttl_secs must be at least 1");
        }
        if self.phones && self.backend != BrowserBackend::Remote {
            anyhow::bail!("[browser] phones = true needs backend = \"remote\"");
        }
        if self.backend == BrowserBackend::Remote {
            let url = self.pool_url.as_deref().unwrap_or_default();
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                anyhow::bail!("[browser] backend = \"remote\" needs an http(s) pool_url");
            }
        }
        if let Some(seed) = &self.seed_profile {
            if is_everyday_chrome_profile(seed) {
                anyhow::bail!(
                    "[browser] seed_profile must not be an everyday Chrome profile; \
                     copy it to a dedicated directory first"
                );
            }
            // The remote backend sends the path to the pool, which resolves it
            // on its own host, so only a local seed must exist here.
            if self.backend == BrowserBackend::Local && !seed.is_dir() {
                anyhow::bail!(
                    "[browser] seed_profile {} must be an existing directory",
                    seed.display()
                );
            }
        }
        Ok(())
    }
}

/// True when `path` is (or sits inside) a location where the operator's
/// everyday Chrome keeps its profile on macOS, Linux or Windows.
fn is_everyday_chrome_profile(path: &Path) -> bool {
    let normalized = path
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    [
        "library/application support/google/chrome",
        ".config/google-chrome",
        "appdata/local/google/chrome/user data",
    ]
    .iter()
    .any(|marker| normalized.contains(marker))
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
        self.browser.validate()?;
        if let Some(offshore) = &self.offshore {
            offshore.validate()?;
        }
        if let Some(voice) = &self.voice {
            if let Some(stt) = &voice.stt {
                stt.validate()?;
            }
            if let Some(tts) = &voice.tts {
                tts.validate()?;
            }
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
    fn voice_tts_config_picks_its_chain_and_refuses_bad_values() {
        let parse = |body: &str| {
            let cfg: DaemonConfig = toml::from_str(&format!("[voice.tts]\n{body}")).unwrap();
            cfg.voice.unwrap().tts.unwrap()
        };
        for (body, chain) in [
            ("", vec!["xai"]),
            ("local_url='http://127.0.0.1:8880'", vec!["local", "xai"]),
            (
                "providers=['local']\nlocal_url='http://127.0.0.1:8880'\nlocal_voice='v'\nlocal_model='m'",
                vec!["local"],
            ),
        ] {
            let tts = parse(body);
            assert_eq!(tts.effective_providers(), chain, "{body}");
            tts.validate().unwrap();
        }
        for body in [
            "providers=[]",
            "providers=['openai']",
            "providers=['local']",
            "local_url='127.0.0.1:8880'",
        ] {
            assert!(parse(body).validate().is_err(), "{body}");
        }
        assert!(toml::from_str::<DaemonConfig>("[voice.tts]\nlocal_kind='x'").is_err());
    }

    #[test]
    fn voice_stt_config_distinguishes_omitted_and_empty_providers() {
        let absent: DaemonConfig = toml::from_str("").unwrap();
        assert!(absent.voice.is_none());
        let omitted: DaemonConfig =
            toml::from_str("[voice.stt]\nlocal_url='http://local'").unwrap();
        let stt = omitted.voice.unwrap().stt.unwrap();
        assert_eq!(stt.effective_providers(), vec!["local", "xai"]);
        assert!(stt.validate().is_ok());
        let mut edited = stt.clone();
        edited.providers = vec!["openai".to_owned()];
        assert!(edited.validate().is_err());
        let encoded = toml::to_string(&stt).unwrap();
        assert!(!encoded.contains("providers"));
        let round_tripped: VoiceSttConfig = toml::from_str(&encoded).unwrap();
        assert_eq!(round_tripped.effective_providers(), vec!["local", "xai"]);
        let explicit: DaemonConfig = toml::from_str("[voice.stt]\nproviders=[]").unwrap();
        assert!(explicit.voice.unwrap().stt.unwrap().validate().is_err());
        let defaulted: DaemonConfig = toml::from_str("[voice.stt]").unwrap();
        assert_eq!(
            defaulted.voice.unwrap().stt.unwrap().effective_providers(),
            vec!["xai"]
        );
    }

    #[test]
    fn voice_stt_config_validates_providers_kind_and_urls() {
        let all: DaemonConfig = toml::from_str("[voice.stt]\nproviders=['local','xai','openai']\nlocal_url='http://local'\nlocal_kind='whispercpp'\nlocal_model='m'\nopenai_url='https://api.openai.com'\nopenai_model='m'").unwrap();
        all.voice.unwrap().stt.unwrap().validate().unwrap();
        for text in [
            "[voice.stt]\nproviders=['bad']",
            "[voice.stt]\nlocal_kind='bad'",
            "[voice.stt]\nproviders=['local']",
            "[voice.stt]\nproviders=['openai']\nopenai_url='https://example.com'",
            "[voice.stt]\nproviders=['local']\nlocal_url='localhost:8080'",
            "[voice.stt]\nproviders=['openai']\nopenai_url='not a URL'\nopenai_model='m'",
        ] {
            let cfg: DaemonConfig = toml::from_str(text).unwrap();
            assert!(
                cfg.voice.unwrap().stt.unwrap().validate().is_err(),
                "{text}"
            );
        }
    }

    #[test]
    fn is_http_base_url_requires_http_scheme_and_host() {
        assert!(is_http_base_url("http://local"));
        assert!(is_http_base_url("https://api.openai.com/v1"));
        assert!(is_http_base_url("http://127.0.0.1:8080"));
        assert!(!is_http_base_url("ftp://host"));
        assert!(!is_http_base_url("file:///tmp/x"));
        assert!(!is_http_base_url("not a url"));
        assert!(!is_http_base_url(""));
    }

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
    fn a_hands_role_can_name_either_local_engine_with_the_other_as_backup() {
        let ollama = ("ollama/qwen4:35b", "http://127.0.0.1:11434/v1");
        let llama_cpp = ("llama-cpp/deepseek-flash", "http://127.0.0.1:8110/v1");
        for (first, backup) in [(ollama, llama_cpp), (llama_cpp, ollama)] {
            let cfg: DaemonConfig =
                toml::from_str(&format!("[roles]\nhands = \"{}\"\n", first.0)).unwrap();
            let env = ocean_providers::ProviderEnv {
                vars: [
                    ("OCEAN_MODEL", cfg.role_model("hands").unwrap()),
                    ("OCEAN_OLLAMA_BASE_URL", ollama.1),
                    ("OCEAN_LLAMA_CPP_BASE_URL", llama_cpp.1),
                    // The hosted entry is there to be refused.
                    (
                        ocean_providers::ENV_LOCAL_FALLBACK,
                        &format!("anthropic/claude-sonnet-4, {}", backup.0),
                    ),
                    ("ANTHROPIC_API_KEY", "test-key"),
                ]
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .into(),
                ..Default::default()
            };
            let route = |s: &ocean_providers::ModelSelection| {
                (
                    format!("{}/{}", s.provider.as_str(), s.model),
                    s.base_url.clone(),
                )
            };
            let picked = ocean_providers::resolve_provider_config(&env).unwrap();
            assert_eq!(route(&picked.selection), (first.0.into(), first.1.into()));
            let next: Vec<_> = ocean_providers::fallback_candidates_for(&env, &picked.selection)
                .iter()
                .map(|c| route(&c.selection))
                .collect();
            assert_eq!(next, vec![(backup.0.into(), backup.1.into())]);
        }
    }

    #[test]
    fn no_roles_table_means_no_advisor() {
        let cfg = DaemonConfig::default();
        assert_eq!(cfg.role_model("fast"), None);
        assert_eq!(cfg.advisor_model(), None);
    }

    #[test]
    fn delete_guard_section_keeps_valid_entries_and_describes_the_rest() {
        let body = r#"
            [delete_guard]
            protect = ["~/important", "/srv/data", "relative/path", 3]
            keep_children = "~/projects"
            protected = ["~/typo"]
        "#;
        let section = load_toml(body).unwrap().delete_guard;
        assert_eq!(section.protect, ["~/important", "/srv/data"]);
        assert!(section.keep_children.is_empty());
        let mut problems = section.problems.clone();
        problems.sort();
        assert_eq!(
            problems,
            [
                "delete_guard has a setting other than protect and keep_children",
                "delete_guard.keep_children is not a list",
                "delete_guard.protect entry 3 is not an absolute or ~/ path",
                "delete_guard.protect entry 4 is not an absolute or ~/ path",
            ]
        );
        assert!(load_toml("").unwrap().delete_guard.is_default());
        assert!(!load_toml("delete_guard = 1")
            .unwrap()
            .delete_guard
            .problems
            .is_empty());
    }

    #[test]
    fn delete_guard_section_survives_mistakes_elsewhere_in_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let load = |body: &str| {
            std::fs::write(dir.path().join("ocean.toml"), body).unwrap();
            DeleteGuardSection::load(dir.path())
        };
        assert!(DeleteGuardSection::load(dir.path()).is_default());
        let section = load("roles = 5\n[delete_guard]\nprotect = ['/srv/data']");
        assert_eq!(section.protect, ["/srv/data"]);
        assert!(section.problems.is_empty());
        assert!(DaemonConfig::load(dir.path()).is_err());

        let section = load("not toml");
        assert!(section.protect.is_empty());
        assert_eq!(section.problems.len(), 1);
    }

    fn load_toml(body: &str) -> anyhow::Result<DaemonConfig> {
        let dir = std::env::temp_dir().join(format!("ocean-cfg-browser-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ocean.toml"), body).unwrap();
        let loaded = DaemonConfig::load(&dir);
        let _ = std::fs::remove_dir_all(dir);
        loaded
    }

    #[test]
    fn browser_section_defaults_to_local_headless() {
        for body in ["", "[browser]\n"] {
            let browser = load_toml(body).unwrap().browser;
            assert_eq!(browser, BrowserSection::default());
            assert_eq!(browser.backend, BrowserBackend::Local);
            assert_eq!(browser.local_mode, BrowserLocalMode::Shared);
            assert!(!browser.headful && !browser.fallback_local);
            assert_eq!((browser.max_sessions, browser.idle_secs), (4, 900));
            assert_eq!(browser.takeover_ttl_secs, 120);
            assert!(!browser.phones);
            assert_eq!(browser.release_after_turn_secs, 300);
        }
        // An untouched section is not written back into the file.
        let text = toml::to_string(&DaemonConfig::default()).unwrap();
        assert!(!text.contains("browser"), "{text}");
    }

    #[test]
    fn browser_section_loads_the_remote_backend() {
        let browser = load_toml(
            r#"
            [browser]
            backend = "remote"
            pool_url = "http://pool.test:7790"
            fallback_local = true
            max_sessions = 8
            idle_secs = 60
            phones = true
            "#,
        )
        .unwrap()
        .browser;
        assert_eq!(browser.backend, BrowserBackend::Remote);
        assert_eq!(browser.pool_url.as_deref(), Some("http://pool.test:7790"));
        assert!(browser.fallback_local);
        assert_eq!((browser.max_sessions, browser.idle_secs), (8, 60));
        assert!(browser.phones);
    }

    #[test]
    fn browser_section_loads_per_session_local_mode() {
        let browser = load_toml("[browser]\nlocal_mode = \"per_session\"\nheadful = true")
            .unwrap()
            .browser;
        assert_eq!(browser.local_mode, BrowserLocalMode::PerSession);
        assert_eq!(browser.backend, BrowserBackend::Local);
        assert!(browser.headful);
    }

    #[test]
    fn browser_section_rejects_bad_values() {
        for (body, expected) in [
            (
                "[browser]\nbackend = \"remote\"",
                "needs an http(s) pool_url",
            ),
            ("[browser]\nphones = true", "phones = true needs backend"),
            (
                "[browser]\nbackend = \"remote\"\npool_url = \"pool.test\"",
                "needs an http(s) pool_url",
            ),
            ("[browser]\nmax_sessions = 0", "max_sessions"),
            ("[browser]\nidle_secs = 0", "idle_secs"),
            ("[browser]\ntakeover_ttl_secs = 0", "takeover_ttl_secs"),
            (
                "[browser]\nrelease_after_turn_secs = 0",
                "release_after_turn_secs",
            ),
            ("[browser]\nbackend = \"cloud\"", "unknown variant"),
            ("[browser]\nlocal_mode = \"private\"", "unknown variant"),
            ("[browser]\ntoken = \"secret\"", "unknown field"),
            (
                "[browser]\nseed_profile = \"/definitely/not/here\"",
                "existing directory",
            ),
            (
                "[browser]\nseed_profile = \"/home/u/.config/google-chrome/Default\"",
                "everyday Chrome profile",
            ),
            (
                "[browser]\nseed_profile = \"/Users/u/Library/Application Support/Google/Chrome\"",
                "everyday Chrome profile",
            ),
            (
                "[browser]\nseed_profile = \"C:\\\\Users\\\\u\\\\AppData\\\\Local\\\\Google\\\\Chrome\\\\User Data\"",
                "everyday Chrome profile",
            ),
        ] {
            let error = format!("{:#}", load_toml(body).unwrap_err());
            assert!(error.contains(expected), "{body}: {error}");
        }
    }

    #[test]
    fn browser_section_accepts_an_existing_seed_profile_directory() {
        let seed = std::env::temp_dir().join(format!("ocean-cfg-seed-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&seed).unwrap();
        let body = format!(
            "[browser]\nheadful = true\nseed_profile = {:?}\nmax_sessions = 2\nidle_secs = 30",
            seed.to_string_lossy()
        );
        let browser = load_toml(&body).unwrap().browser;
        let _ = std::fs::remove_dir_all(&seed);
        assert!(browser.headful);
        assert_eq!(browser.seed_profile.as_deref(), Some(seed.as_path()));
        assert_eq!((browser.max_sessions, browser.idle_secs), (2, 30));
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
