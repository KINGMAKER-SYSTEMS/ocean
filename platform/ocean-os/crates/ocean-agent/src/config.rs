//! What the sections of `<config_dir>/ocean.toml` can say, and the rules each
//! must meet. [`Settings`](crate::Settings) reads the file.
//!
//! The file is optional and grows one section at a time.
//!
//! Secrets are never stored here. Each server lists the *names* of the env vars
//! it needs (`env = ["LINEAR_API_KEY"]`); the values are resolved from the
//! daemon's process environment, or else from `tools.env`, at spawn time.
//!
//! `GET /health` shows why a section was refused, so a `validate` here never
//! quotes a value.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::num::{NonZeroU32, NonZeroU64};
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use ocean_hooks::HooksConfig;
use ocean_mcp::McpServerConfig;
use ocean_spawn::folder::{ask, NoAnswer};
use serde::{Deserialize, Serialize};

/// The sections of `ocean.toml` that can be used. The default allows nothing,
/// not even what a file without a section gets: that is for
/// [`Settings`](crate::Settings) to fill in.
#[derive(Debug, Clone, Default)]
pub struct DaemonConfig {
    pub mcp: McpSection,
    pub hooks: HooksConfig,
    pub voice: VoiceSection,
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
    /// default for spoken turns and call answers that pick no model themselves, and `helper`
    /// for helpers whose agent names none.
    /// A value may also name another role: with `slow = "anthropic/claude-opus-4"`
    /// and `advisor = "slow"`, the advisor runs on anthropic/claude-opus-4. The
    /// chain resolves once at config load, through any number of roles; a cycle is
    /// detected with a visited set, and every role whose chain meets one is dropped
    /// from the table — it behaves like an unknown role — with one `warn` naming them.
    /// Absent/empty `[roles]` →
    /// behavior is 100% unchanged and the advisor is off (zero cost).
    pub roles: HashMap<String, String>,
    /// Total provider round ceilings in seconds, keyed by provider or by
    /// "provider/model". Exact routes take precedence over provider defaults.
    pub provider_round_timeout_secs: HashMap<String, NonZeroU32>,
    /// Retry overrides keyed by provider or "provider/model". Exact routes win.
    pub provider_retry: HashMap<String, ProviderRetryConfig>,
    /// The `[offshore]` table: dispatch agent work to a remote Ocean daemon
    /// (reachable over the tailnet) inside per-job git worktrees. `None` →
    /// the offshore tool family is not registered.
    pub offshore: Option<OffshoreSection>,
    /// The `[browser]` table: where sessions' browsers come from. `None` → no
    /// browser. A file without the table gets the default one: local, one
    /// shared visible Chrome on the persistent profile.
    pub browser: Option<BrowserSection>,
    /// Opt-in ordered recipients for the permission-gated `web_search` tool.
    pub web_search: Option<WebSearchConfig>,
    /// Operator grants for importing named compatibility sources in a workspace.
    pub project_compatibility: Vec<ProjectCompatibility>,
    pub project_mcp: Vec<ProjectMcpApproval>,
    /// More folders for the bash tool's delete guard to protect.
    pub delete_guard: DeleteGuardSection,
    /// `None` → the copies of the data stay on one disk.
    pub copies: Option<CopiesSection>,
    pub github: GithubSection,
    /// `None` → no model names a chat. A file without the table gets the default
    /// one, which lets it.
    pub titles: Option<TitlesSection>,
    /// `None` → no limit. A file without the table gets the default one.
    pub storage: Option<StorageSection>,
    /// `None` → the terminal is quiet, because the table is broken. The daemon
    /// itself does not use it.
    pub alerts: Option<AlertsSection>,
    pub code: CodeSection,
    pub walls: WallsSection,
    pub native_cli: NativeCliSection,
}

/// The `[native_cli]` table.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeCliSection {
    /// Whether Grok and Antigravity go on with one conversation in a person's chat. Off
    /// until somebody has measured what they remember of it and what it costs.
    pub resume: bool,
}

/// The `[code]` table.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CodeSection {
    pub starting_pack: StartingPack,
}

/// Which chats begin with the code that their task names.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StartingPack {
    #[default]
    Off,
    /// Half of the factory jobs, to compare them with the others.
    Trial,
    On,
}

/// The `[github]` table.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GithubSection {
    /// Whether the GitHub views ask `gh`, with the login that the owner gave it,
    /// and so also show private repositories.
    pub use_gh: bool,
}

/// The `[titles]` table.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TitlesSection {
    /// Whether a small model names the chats that a person leads.
    pub automatic: bool,
}

impl Default for TitlesSection {
    fn default() -> Self {
        Self { automatic: true }
    }
}

/// The `[alerts]` table: how the terminal calls somebody who looks away while a
/// call waits for an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AlertsSection {
    pub bell: bool,
    /// An alert of the desktop, in the terminals that can show one.
    pub desktop: bool,
}

impl Default for AlertsSection {
    fn default() -> Self {
        Self {
            bell: true,
            desktop: true,
        }
    }
}

/// The `[walls]` table: around whose commands Ocean puts a wall.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WallsSection {
    /// The commands of AgentsWorld's factory.
    pub factory: Walls,
}

/// Blocking is not here yet: until everything that a model starts goes through a wall,
/// one that blocks would promise too much.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Walls {
    #[default]
    Off,
    /// Count what a wall would have blocked, and block nothing.
    Record,
}

/// The `[copies]` table.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CopiesSection {
    /// The folder on another disk that gets the newest copy once a day.
    pub second_disk: PathBuf,
}

/// The `[storage]` table.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageSection {
    /// How many GB everything that Ocean deletes by itself may take up together.
    pub limit_gb: NonZeroU64,
}

impl StorageSection {
    pub fn limit_bytes(&self) -> u64 {
        self.limit_gb.get().saturating_mul(1_000_000_000)
    }
}

impl Default for StorageSection {
    fn default() -> Self {
        Self {
            limit_gb: const { NonZeroU64::new(10).unwrap() },
        }
    }
}

/// The `[delete_guard]` table. Both lists can only add protection.
///
/// ```toml
/// [delete_guard]
/// protect = ["~/important"]      # nothing inside can be deleted
/// keep_children = ["~/projects"] # each item directly inside is kept
/// ```
#[derive(Debug, Clone, Default)]
pub struct DeleteGuardSection {
    /// Absolute paths, or paths that start with `~/`.
    pub protect: Vec<String>,
    pub keep_children: Vec<String>,
}

/// The `[voice]` table.
#[derive(Debug, Clone, Default)]
pub struct VoiceSection {
    pub stt: Option<VoiceSttConfig>,
    /// Who speaks `POST /v1/voice/tts` replies. `None` → nobody. A file without
    /// the table gets the default one: xAI.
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
    /// No provider, for a table that cannot be used.
    pub fn nobody() -> Self {
        Self {
            providers: Some(Vec::new()),
            ..Self::default()
        }
    }

    pub fn effective_providers(&self) -> Vec<&str> {
        match (&self.providers, &self.local_url) {
            (Some(providers), _) => providers.iter().map(String::as_str).collect(),
            (None, Some(_)) => vec!["local", "xai"],
            (None, None) => vec!["xai"],
        }
    }

    pub fn validate(&self) -> Result<()> {
        let providers = self.effective_providers();
        ensure!(!providers.is_empty(), "`providers` must not be empty");
        ensure!(
            providers.iter().all(|p| ["local", "xai"].contains(p)),
            "`providers` can only be `local` and `xai`"
        );
        if providers.contains(&"local") {
            ensure!(
                self.local_url.as_deref().is_some_and(is_http_base_url),
                "`local_url` must be an absolute HTTP(S) URL with a host"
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
    pub fn validate(&self) -> Result<()> {
        let providers = self.effective_providers();
        ensure!(!providers.is_empty(), "`providers` must not be empty");
        ensure!(
            providers
                .iter()
                .all(|p| ["local", "xai", "openai"].contains(p)),
            "`providers` can only be `local`, `xai` and `openai`"
        );
        ensure!(
            ["openai", "whispercpp"].contains(&self.local_kind.as_str()),
            "`local_kind` must be `openai` or `whispercpp`"
        );
        if providers.contains(&"local") {
            ensure!(
                self.local_url.as_deref().is_some_and(is_http_base_url),
                "`local_url` must be an absolute HTTP(S) URL with a host"
            );
        }
        if providers.contains(&"openai") {
            ensure!(
                self.openai_url.as_deref().is_some_and(is_http_base_url),
                "`openai_url` must be an absolute HTTP(S) URL with a host"
            );
            ensure!(
                self.openai_model.as_deref().is_some_and(|s| !s.is_empty()),
                "the `openai` provider needs an `openai_model`"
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

/// Where the folders are without links that trusted projects have as their `root`. `None` is
/// no folder.
#[derive(Debug)]
pub(crate) struct ProjectRoots(HashMap<PathBuf, io::Result<Option<PathBuf>>>);

impl ProjectRoots {
    /// All at once: every turn reads the settings, also one in another folder, and may not
    /// wait for one dead disk after the other.
    pub(crate) fn look_at(roots: Vec<PathBuf>) -> Self {
        Self(ask(roots, |root: &PathBuf| {
            let real = root.canonicalize()?;
            Ok(real.is_dir().then_some(real))
        }))
    }
}

impl ProjectCompatibility {
    pub(crate) fn validate(&self, roots: &ProjectRoots) -> Result<()> {
        ensure!(self.root.is_absolute(), "`root` must be absolute");
        let real = roots.0.get(&self.root).ok_or(NoAnswer)?;
        let real = real.as_ref().ok().context("`root` cannot be resolved")?;
        ensure!(
            real.as_ref().map(|real| real.as_os_str()) == Some(self.root.as_os_str()),
            "`root` must be a canonical directory"
        );
        ensure!(!self.sources.is_empty(), "`sources` must not be empty");
        let mut seen = HashSet::new();
        ensure!(
            self.sources.iter().all(|source| seen.insert(source)),
            "`sources` names a source twice"
        );
        Ok(())
    }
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

    /// The word for it in `ocean.toml`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Opencode => "opencode",
        }
    }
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

/// Resolve `[roles]` values that name another role through that role, once at
/// config load: a value that is exactly the name of another key resolves to what
/// that key resolves to, transitively; a value that names no role is unchanged. A
/// cycle (`a = "b"` and `b = "a"`, or `a = "a"`) is detected with a visited set:
/// every role whose chain meets one is dropped from the table — it then behaves
/// like an unknown role — and one `warn` names them. The walk never hangs and
/// never panics.
pub(crate) fn resolve_role_aliases(roles: &HashMap<String, String>) -> HashMap<String, String> {
    let mut resolved = HashMap::with_capacity(roles.len());
    let mut dropped: Vec<&str> = Vec::new();
    for role in roles.keys() {
        match follow_role_chain(roles, role) {
            Some(target) => {
                resolved.insert(role.clone(), target);
            }
            None => dropped.push(role.as_str()),
        }
    }
    if !dropped.is_empty() {
        dropped.sort_unstable();
        tracing::warn!(
            roles = %dropped.join(", "),
            "[roles] cycle: these roles resolve through each other in a loop and are left unresolved"
        );
    }
    resolved
}

/// The alias `start` resolves to, or `None` when its chain meets a cycle.
fn follow_role_chain(roles: &HashMap<String, String>, start: &str) -> Option<String> {
    let mut visited = HashSet::from([start]);
    let mut current = roles.get(start)?;
    while let Some(next) = roles.get(current.as_str()) {
        if !visited.insert(next.as_str()) {
            return None;
        }
        current = next;
    }
    Some(current.clone())
}

/// The `[mcp]` table, holding the `[[mcp.server]]` array.
#[derive(Debug, Clone, Default)]
pub struct McpSection {
    pub server: Vec<McpServerConfig>,
    /// The entries that cannot be used but have a usable name, by that name,
    /// and why.
    pub refused: BTreeMap<String, String>,
}

const MAX_SEARCH_PROVIDERS: usize = 3;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WebSearchConfig {
    pub providers: Vec<SearchProviderConfig>,
}

impl WebSearchConfig {
    pub(crate) fn validate(&self, servers: &[McpServerConfig]) -> Result<()> {
        ensure!(
            (1..=MAX_SEARCH_PROVIDERS).contains(&self.providers.len()),
            "`providers` must have 1 to {MAX_SEARCH_PROVIDERS} entries"
        );
        let (mut names, mut recipients) = (HashSet::new(), HashSet::new());
        for provider in &self.providers {
            ensure!(
                valid_search_name(&provider.name) && valid_search_name(&provider.server),
                "`name` and `server` must be 1–64 ASCII letters, digits or hyphens"
            );
            ensure!(
                names.insert(&provider.name) && recipients.insert(&provider.server),
                "every `name` and every `server` must be unique"
            );
            ensure!(
                servers
                    .iter()
                    .any(|server| server.name == provider.server && server.enabled),
                "every `server` must be an enabled `[[mcp.server]]` that can be used"
            );
        }
        Ok(())
    }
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
    pub(crate) fn validate(&self) -> Result<()> {
        for (key, value) in [
            ("max_sessions", self.max_sessions as u64),
            ("idle_secs", self.idle_secs),
            ("release_after_turn_secs", self.release_after_turn_secs),
            ("takeover_ttl_secs", self.takeover_ttl_secs),
        ] {
            ensure!(value > 0, "`{key}` must be at least 1");
        }
        ensure!(
            !self.phones || self.backend == BrowserBackend::Remote,
            "`phones = true` needs `backend = \"remote\"`"
        );
        if self.backend == BrowserBackend::Remote {
            let url = self.pool_url.as_deref().unwrap_or_default();
            ensure!(
                url.starts_with("http://") || url.starts_with("https://"),
                "`backend = \"remote\"` needs an http(s) `pool_url`"
            );
        }
        if let Some(seed) = &self.seed_profile {
            ensure!(
                !is_everyday_chrome_profile(seed),
                "`seed_profile` must not be an everyday Chrome profile; \
                 copy it to a dedicated directory first"
            );
            // The remote backend sends the path to the pool, which resolves it
            // on its own host, so only a local seed must exist here.
            ensure!(
                self.backend == BrowserBackend::Remote || seed.is_dir(),
                "`seed_profile` must be an existing directory"
            );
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
/// remote_url = "http://box.example:4780"
/// ssh_host   = "me@box.example"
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

    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.remote_url.starts_with("http://") || self.remote_url.starts_with("https://"),
            "`remote_url` must be an http(s) URL"
        );
        ensure!(
            !self.ssh_host.trim().is_empty(),
            "`ssh_host` must not be empty"
        );
        Ok(())
    }
}

pub(crate) fn valid_search_name(name: &str) -> bool {
    (1..=64).contains(&name.len()) && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> DaemonConfig {
        let settings = crate::settings::parse(text.as_bytes()).unwrap();
        assert_eq!(settings.problems, [], "{text}");
        settings.config
    }

    /// The one thing that is wrong with `text`.
    fn problem(text: &str) -> String {
        let problems = crate::settings::parse(text.as_bytes()).unwrap().problems;
        assert_eq!(problems.len(), 1, "{text}: {problems:?}");
        problems[0].to_string()
    }

    #[test]
    fn voice_tts_config_picks_its_chain_and_refuses_bad_values() {
        for (body, chain) in [
            ("", vec!["xai"]),
            ("local_url='http://127.0.0.1:8880'", vec!["local", "xai"]),
            (
                "providers=['local']\nlocal_url='http://127.0.0.1:8880'\nlocal_voice='v'\nlocal_model='m'",
                vec!["local"],
            ),
        ] {
            let tts = read(&format!("[voice.tts]\n{body}")).voice.tts.unwrap();
            assert_eq!(tts.effective_providers(), chain, "{body}");
        }
        for body in [
            "providers=[]",
            "providers=['openai']",
            "providers=['local']",
            "local_url='127.0.0.1:8880'",
            "local_kind='x'",
        ] {
            let error = problem(&format!("[voice.tts]\n{body}"));
            assert!(error.starts_with("voice.tts, line "), "{error}");
        }
        assert!(VoiceTtsConfig::nobody().effective_providers().is_empty());
    }

    #[test]
    fn voice_stt_config_distinguishes_omitted_and_empty_providers() {
        assert!(read("").voice.stt.is_none());
        let stt = read("[voice.stt]\nlocal_url='http://local'").voice.stt;
        let stt = stt.unwrap();
        assert_eq!(stt.effective_providers(), vec!["local", "xai"]);
        let mut edited = stt.clone();
        edited.providers = vec!["openai".to_owned()];
        assert!(edited.validate().is_err());
        let encoded = toml::to_string(&stt).unwrap();
        assert!(!encoded.contains("providers"));
        let round_tripped: VoiceSttConfig = toml::from_str(&encoded).unwrap();
        assert_eq!(round_tripped.effective_providers(), vec!["local", "xai"]);
        assert!(problem("[voice.stt]\nproviders=[]").contains("must not be empty"));
        let defaulted = read("[voice.stt]").voice.stt.unwrap();
        assert_eq!(defaulted.effective_providers(), vec!["xai"]);
    }

    #[test]
    fn voice_stt_config_validates_providers_kind_and_urls() {
        read("[voice.stt]\nproviders=['local','xai','openai']\nlocal_url='http://local'\nlocal_kind='whispercpp'\nlocal_model='m'\nopenai_url='https://api.openai.com'\nopenai_model='m'");
        for (body, setting) in [
            ("providers=['bad']", "`providers`"),
            ("local_kind='bad'", "`local_kind`"),
            ("providers=['local']", "`local_url`"),
            (
                "providers=['openai']\nopenai_url='https://example.com'",
                "`openai_model`",
            ),
            (
                "providers=['local']\nlocal_url='localhost:8080'",
                "`local_url`",
            ),
            (
                "providers=['openai']\nopenai_url='not a URL'\nopenai_model='m'",
                "`openai_url`",
            ),
        ] {
            let error = problem(&format!("[voice.stt]\n{body}"));
            assert!(error.contains(setting), "{body}: {error}");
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
        let secs = read("[provider_round_timeout_secs]\nglm = 900\n'glm/glm-5.4' = 2400")
            .provider_round_timeout_secs;
        assert_eq!(secs["glm"].get(), 900);
        assert_eq!(secs["glm/glm-5.4"].get(), 2400);
        assert_eq!(
            problem("[provider_round_timeout_secs]\nglm = 0"),
            "provider_round_timeout_secs, line 2: wrong value, expected a whole number above 0"
        );
    }

    #[test]
    fn provider_retry_config_parses_partial_overrides_and_rejects_invalid_values() {
        let retry = read(
            "[provider_retry]\nglm = { max_attempts = 8 }\n'glm/glm-5.4' = { base_backoff_ms = 2000, max_backoff_ms = 30000 }",
        )
        .provider_retry;
        assert_eq!(retry["glm"].max_attempts, Some(8));
        assert_eq!(retry["glm/glm-5.4"].base_backoff_ms, Some(2000));
        for (value, expected) in [
            ("{ max_attempts = 'many' }", "wrong type"),
            ("{ unknown = 1 }", "unknown setting"),
        ] {
            let error = problem(&format!("[provider_retry]\nglm = {value}"));
            assert!(error.contains(expected), "{error}");
        }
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

    const SERVER: &str = "[[mcp.server]]\nname = \"brave\"\ncommand = \"fixture\"\n";
    const SEARCH: &str =
        "[[web_search.providers]]\nname = \"primary\"\nadapter = \"brave_mcp\"\nserver = \"brave\"\n";

    #[test]
    fn web_search_configuration_resolves_named_instances_in_order() {
        let text = [
            &SERVER.replace("brave", "first"),
            &SERVER.replace("brave", "second"),
            &SEARCH.replace("\"brave\"", "\"second\""),
            &SEARCH
                .replace("\"brave\"", "\"first\"")
                .replace("primary", "backup"),
        ];
        let providers = read(&text.map(String::as_str).concat())
            .web_search
            .unwrap()
            .providers;
        assert_eq!(providers[0].server, "second");
        assert_eq!(providers[1].server, "first");
        assert!(matches!(providers[1].adapter, SearchAdapter::BraveMcp));
    }

    #[test]
    fn web_search_configuration_rejects_unbound_or_ambiguous_recipients() {
        let good = format!("{SERVER}{SEARCH}");
        read(&good);
        for (text, expected) in [
            (
                format!("{SERVER}[web_search]\nproviders = []"),
                "1 to 3 entries",
            ),
            (format!("{SERVER}{}", SEARCH.repeat(4)), "1 to 3 entries"),
            (
                format!("{good}{}", SEARCH.replace("\"brave\"", "\"another\"")),
                "unique",
            ),
            (
                format!("{good}{}", SEARCH.replace("primary", "backup")),
                "unique",
            ),
            (SEARCH.into(), "enabled `[[mcp.server]]`"),
            (
                format!("{SERVER}enabled = false\n{SEARCH}"),
                "enabled `[[mcp.server]]`",
            ),
            (good.replace("primary", "two words"), "ASCII letters"),
            (good.replace("brave_mcp", "automatic"), "unknown value"),
        ] {
            let error = problem(&text);
            assert!(error.starts_with("web_search"), "{error}");
            assert!(error.contains(expected), "{text}: {error}");
        }
    }

    #[test]
    fn loads_mcp_servers_and_hooks() {
        let cfg = read(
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
        );
        assert_eq!(cfg.mcp.server.len(), 1);
        assert_eq!(cfg.mcp.server[0].name, "brave");
        assert_eq!(cfg.mcp.server[0].env, vec!["BRAVE_API_KEY".to_string()]);
        let [stop] = cfg.hooks.commands_for(ocean_hooks::HookEvent::Stop) else {
            panic!("{:?}", cfg.hooks);
        };
        assert_eq!(stop.command, "/tmp/stop-hook.sh");
        assert_eq!(stop.timeout_secs, 9);
    }

    #[test]
    fn roles_table_resolves_known_and_unknown() {
        let cfg = read(
            r#"
            [roles]
            fast = "deepseek/deepseek-chat"
            advisor = "anthropic/claude-sonnet-4"
            blank = ""
            " Mixed Role " = "  spaced alias  "
            "#,
        );
        // Known role → its alias, letter for letter.
        assert_eq!(cfg.role_model("fast"), Some("deepseek/deepseek-chat"));
        assert_eq!(cfg.role_model("blank"), Some(""));
        assert_eq!(cfg.role_model(" Mixed Role "), Some("  spaced alias  "));
        // Unknown role → None (caller falls back to default model).
        assert_eq!(cfg.role_model("nope"), None);
        // The advisor switch is derived from the same table.
        assert_eq!(cfg.advisor_model(), Some("anthropic/claude-sonnet-4"));
    }

    #[test]
    fn a_role_may_name_another_role_and_resolves_through_it() {
        let cfg = read(
            r#"
            [roles]
            slow = "anthropic/claude-opus-4"
            advisor = "slow"
            helper = "fast"
            fast = "deepseek/deepseek-v4-flash"
            "#,
        );
        // The issue's table: the advisor runs on what `slow` names.
        assert_eq!(cfg.role_model("advisor"), Some("anthropic/claude-opus-4"));
        assert_eq!(cfg.advisor_model(), Some("anthropic/claude-opus-4"));
        assert_eq!(cfg.role_model("helper"), Some("deepseek/deepseek-v4-flash"));
        // A value that names no role is unchanged.
        assert_eq!(cfg.role_model("slow"), Some("anthropic/claude-opus-4"));
    }

    #[test]
    fn a_role_chain_resolves_transitively() {
        let cfg = read(
            r#"
            [roles]
            one = "two"
            two = "three"
            three = "anthropic/claude-opus-4"
            "#,
        );
        assert_eq!(cfg.role_model("one"), Some("anthropic/claude-opus-4"));
        assert_eq!(cfg.role_model("two"), Some("anthropic/claude-opus-4"));
    }

    #[test]
    fn a_role_cycle_is_dropped_without_hanging() {
        let cfg = read(
            r#"
            [roles]
            a = "b"
            b = "a"
            self = "self"
            into = "a"
            fine = "anthropic/claude-opus-4"
            "#,
        );
        // Every role whose chain meets the cycle is gone: it behaves like an unknown role.
        for dropped in ["a", "b", "self", "into"] {
            assert_eq!(cfg.role_model(dropped), None);
        }
        // Roles that resolve are untouched.
        assert_eq!(cfg.role_model("fine"), Some("anthropic/claude-opus-4"));
    }

    #[test]
    fn a_hands_role_can_name_either_local_engine_with_the_other_as_backup() {
        let ollama = ("ollama/qwen4:35b", "http://127.0.0.1:11434/v1");
        let llama_cpp = ("llama-cpp/deepseek-flash", "http://127.0.0.1:8110/v1");
        for (first, backup) in [(ollama, llama_cpp), (llama_cpp, ollama)] {
            let cfg = read(&format!("[roles]\nhands = \"{}\"\n", first.0));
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
            let next: Vec<_> =
                ocean_providers::turn_fallback_candidates(&env, &[picked], None, false, |_| true)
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
        let text = r#"[delete_guard]
protect = ["~/important", "/srv/data", "relative/path", 3]
keep_children = "~/projects"
protected = ["~/typo"]
"#;
        let settings = crate::settings::parse(text.as_bytes()).unwrap();
        let section = settings.config.delete_guard;
        assert_eq!(section.protect, ["~/important", "/srv/data"]);
        assert!(section.keep_children.is_empty());
        let problems: Vec<_> = settings.problems.iter().map(ToString::to_string).collect();
        assert_eq!(
            problems,
            [
                "delete_guard.protect, line 2: must be an absolute or ~/ path",
                "delete_guard.protect, line 2: wrong type, expected a string",
                "delete_guard.keep_children, line 3: expected a list",
                "delete_guard, line 4: unknown setting, expected one of `protect`, `keep_children`",
            ]
        );
        assert!(problem("delete_guard = 1").contains("expected a table"));
    }

    #[test]
    fn browser_section_defaults_to_local_headless() {
        for body in ["", "[browser]\n"] {
            let browser = read(body).browser.unwrap();
            assert_eq!(browser, BrowserSection::default());
            assert_eq!(browser.backend, BrowserBackend::Local);
            assert_eq!(browser.local_mode, BrowserLocalMode::Shared);
            assert!(!browser.headful && !browser.fallback_local);
            assert_eq!((browser.max_sessions, browser.idle_secs), (4, 900));
            assert_eq!(browser.takeover_ttl_secs, 120);
            assert!(!browser.phones);
            assert_eq!(browser.release_after_turn_secs, 300);
        }
    }

    #[test]
    fn browser_section_loads_the_remote_backend() {
        let browser = read(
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
        .browser
        .unwrap();
        assert_eq!(browser.backend, BrowserBackend::Remote);
        assert_eq!(browser.pool_url.as_deref(), Some("http://pool.test:7790"));
        assert!(browser.fallback_local);
        assert_eq!((browser.max_sessions, browser.idle_secs), (8, 60));
        assert!(browser.phones);
    }

    #[test]
    fn browser_section_loads_per_session_local_mode() {
        let browser = read("[browser]\nlocal_mode = \"per_session\"\nheadful = true")
            .browser
            .unwrap();
        assert_eq!(browser.local_mode, BrowserLocalMode::PerSession);
        assert_eq!(browser.backend, BrowserBackend::Local);
        assert!(browser.headful);
    }

    #[test]
    fn browser_section_rejects_bad_values() {
        let chrome = "everyday Chrome profile";
        for (body, expected) in [
            ("backend = \"remote\"", "needs an http(s) `pool_url`"),
            ("phones = true", "`phones = true` needs `backend"),
            (
                "backend = \"remote\"\npool_url = \"pool.test\"",
                "needs an http(s) `pool_url`",
            ),
            ("max_sessions = 0", "max_sessions"),
            ("idle_secs = 0", "idle_secs"),
            ("takeover_ttl_secs = 0", "takeover_ttl_secs"),
            ("release_after_turn_secs = 0", "release_after_turn_secs"),
            ("backend = \"cloud\"", "unknown value"),
            ("local_mode = \"private\"", "unknown value"),
            ("token = \"secret\"", "unknown setting"),
            (
                "seed_profile = \"/definitely/not/here\"",
                "existing directory",
            ),
            (
                "seed_profile = \"/home/u/.config/google-chrome/Default\"",
                chrome,
            ),
            (
                "seed_profile = \"/home/u/Library/Application Support/Google/Chrome\"",
                chrome,
            ),
            (
                "seed_profile = \"C:\\\\Users\\\\u\\\\AppData\\\\Local\\\\Google\\\\Chrome\\\\User Data\"",
                chrome,
            ),
        ] {
            let error = problem(&format!("[browser]\n{body}"));
            assert!(error.contains(expected), "{body}: {error}");
            assert!(!error.contains("secret") && !error.contains("/u/"), "{error}");
        }
    }

    #[test]
    fn browser_section_accepts_an_existing_seed_profile_directory() {
        let seed = tempfile::tempdir().unwrap();
        let browser = read(&format!(
            "[browser]\nheadful = true\nseed_profile = {:?}\nmax_sessions = 2\nidle_secs = 30",
            seed.path()
        ))
        .browser
        .unwrap();
        assert!(browser.headful);
        assert_eq!(browser.seed_profile.as_deref(), Some(seed.path()));
        assert_eq!((browser.max_sessions, browser.idle_secs), (2, 30));
    }

    #[test]
    fn loads_offshore_section_with_defaults_applied() {
        let offshore = read(
            r#"
            [offshore]
            remote_url = "http://box.example:4780"
            ssh_host = "me@box.example"
            "#,
        )
        .offshore
        .expect("offshore section present");
        assert_eq!(offshore.remote_url, "http://box.example:4780");
        assert_eq!(offshore.ssh_host, "me@box.example");
        // Defaults, applied through the accessors.
        assert_eq!(offshore.ssh_bin(), "/usr/bin/ssh");
        assert_eq!(offshore.remote_root(), "offshore");
        assert_eq!(offshore.turn_timeout_secs(), 900);
        assert!(offshore.enabled, "present table defaults to enabled");
    }

    #[test]
    fn loads_offshore_section_with_every_field_set() {
        let offshore = read(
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
        .offshore
        .expect("offshore section present");
        assert_eq!(offshore.ssh_bin(), "/opt/homebrew/bin/ssh");
        assert_eq!(offshore.remote_root(), "jobs-root");
        assert_eq!(offshore.turn_timeout_secs(), 1200);
        assert!(!offshore.enabled);
    }

    #[test]
    fn offshore_needs_an_http_url_and_an_ssh_host() {
        assert!(read("").offshore.is_none());
        for (url, host, setting) in [
            ("tide-net:4780", "me@tide-net", "`remote_url`"),
            ("http://tide-net:4780", "  ", "`ssh_host`"),
        ] {
            let error = problem(&format!(
                "[offshore]\nremote_url = \"{url}\"\nssh_host = \"{host}\""
            ));
            assert!(error.contains(setting), "{error}");
            assert!(!error.contains("tide-net"), "{error}");
        }
    }
}
