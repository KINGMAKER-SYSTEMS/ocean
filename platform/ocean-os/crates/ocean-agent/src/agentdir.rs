//! Filesystem-first agent definitions — an agent is a **folder**, the way an
//! eve.dev / Next.js app is a folder, but Rust-native and read by the daemon.
//!
//! The daemon classifies *which* agent to run by resolving a name against an
//! agents root directory. Identity comes from the path, never a `name` field
//! inside a file — `agents/researcher/` IS the agent `researcher`.
//!
//! ```text
//! agents/
//!   <name>/
//!     agent.toml        runtime config, see [`AgentConfig`]
//!     instructions.md   base system prompt (the only required slot)
//!     skills/*.md       on-demand procedures, discovered by filename
//!     tools/*           tool allowlist entries, discovered by filename stem
//!     subagents/<id>/   nested agents, same shape, recursive
//! ```
//!
//! This is deliberately the smallest useful core: discover, resolve, compose a
//! system prompt. No build step, no codegen — the daemon reads the tree live,
//! so an operator edits a prompt and the next turn picks it up (same hot-read
//! contract as the existing surface profiles).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Per-agent runtime config, parsed from `agent.toml`. Every field is optional
/// so a bare `instructions.md` folder is already a valid agent (the lazy path);
/// `agent.toml` only exists to override defaults. An unknown key is an error: a
/// misspelled limit must not read as no limit.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AgentConfig {
    /// Gateway/provider model id, e.g. `claude-opus-5`. `None` =
    /// inherit the daemon default.
    #[serde(default)]
    pub model: Option<String>,
    /// Limits the daemon's automatic stand-ins for a selected turn model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<ModelFallback>,
    /// One-line description. Required-by-convention on a subagent: the parent
    /// reads it to decide when to delegate (mirrors eve's subagent rule).
    #[serde(default)]
    pub description: Option<String>,
    /// Tool allowlist by name. Absent = inherit/allow all (no narrowing); an
    /// explicit empty list with no `tools/` files means no tools at all. These
    /// names match already-compiled built-in tools (`ocean_runtime` tool
    /// `name()`s like `web_fetch`, `bash`, `edit`) — tier-0 binding, no rebuild.
    #[serde(default)]
    pub tools: Option<Vec<String>>,
    /// The only tools this agent's turns may use, whatever `tools` says. Empty =
    /// no limit from this key. Each entry is one of:
    ///
    /// - `builtin:<tool>`, or the bare `<tool>` — one tool by its exact name
    /// - `mcp:<server>` — every tool of that MCP server
    /// - `subprocess:<name>` — every tool of that plugin
    ///
    /// The agent's own [`Self::subprocess_capabilities`] need no entry. Room and
    /// device grants belong here too, for a room's owner to approve; a room turn
    /// is limited by that approval instead. They give a direct turn no tool, so a
    /// list of nothing else leaves it without tools, which [`validate`] reports.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Tier-1 **subprocess** capabilities the agent binds when it runs a turn.
    /// Each entry is a concrete, launchable spec: the turn constructs an
    /// `ocean-plugin` `SubprocessPlugin` -> `PluginProvider` from it and merges
    /// the resulting tools into the turn's `CapabilityRegistry` alongside the
    /// built-ins (tools namespaced `plugin__<name>__<tool>`).
    ///
    /// Declared in `agent.toml` as a TOML array of tables:
    ///
    /// ```toml
    /// [[subprocess_capability]]
    /// name = "scrape"                 # namespaces its tools; defaults to command stem
    /// command = "./tools/scrape"      # relative entries resolve against the agent folder
    /// args = ["--stdio"]
    /// cwd = "."                       # optional; defaults to the agent folder
    /// env = { API_BASE = "https://…" } # optional extra child env
    /// ```
    ///
    /// Empty (the default) = a data-only agent that binds no subprocess tools, so
    /// every existing agent folder is unaffected. Fail-soft at bind time: a spec
    /// whose command can't spawn is logged and skipped, never breaking the turn.
    #[serde(default, rename = "subprocess_capability")]
    pub subprocess_capabilities: Vec<SubprocessCapability>,
    /// `false` keeps this agent's turns out of skip-all: they run in automatic
    /// mode at most. `true` gives nothing, because a folder cannot raise the
    /// daemon's permission mode; [`validate`] reports it.
    #[serde(default)]
    pub yolo: Option<bool>,
    /// Only models on the owner's own computers may serve this agent's turns.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local_only: bool,
}

impl AgentConfig {
    /// The capabilities a turn of this agent is limited to, or `None` when it
    /// declares no limit.
    pub fn capability_limit(&self) -> Option<Vec<String>> {
        if self.capabilities.is_empty() {
            return None;
        }
        let mut limit = self.capabilities.clone();
        limit.extend(
            self.subprocess_capabilities
                .iter()
                .map(SubprocessCapability::capability),
        );
        Some(limit)
    }
}

/// A package can forbid substitutions or allow exact model/route identifiers. An
/// id that its provider retired allows the model that took its place.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(
    untagged,
    expecting = "the string \"none\" or a list of exact fallback model identifiers"
)]
pub enum ModelFallback {
    Disabled(NoModelFallback),
    Allow(#[serde(deserialize_with = "deserialize_fallback_patterns")] Vec<String>),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum NoModelFallback {
    None,
}

fn deserialize_fallback_patterns<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    let patterns = Vec::<String>::deserialize(deserializer)?;
    if patterns.iter().any(|pattern| {
        pattern.is_empty()
            || pattern.chars().any(|c| c.is_whitespace() || c.is_control())
            || pattern
                .split_once('/')
                .is_some_and(|(provider, model)| provider.is_empty() || model.is_empty())
    }) {
        return Err(serde::de::Error::custom(
            "expected an exact fallback model or provider/model",
        ));
    }
    Ok(patterns)
}

impl ModelFallback {
    pub(crate) fn allows(&self, selection: &ocean_providers::ModelSelection) -> bool {
        let Self::Allow(patterns) = self else {
            return false;
        };
        let names_it = |pattern: &str| match pattern.split_once('/') {
            Some((provider, model)) => {
                provider == selection.provider.as_str() && model == selection.model
            }
            None => pattern == selection.model,
        };
        patterns.iter().any(|pattern| {
            names_it(pattern)
                || ocean_providers::catalog_model(pattern).is_some_and(|known| {
                    names_it(&if pattern.contains('/') {
                        format!("{}/{}", known.provider, known.id)
                    } else {
                        known.id
                    })
                })
        })
    }

    pub(crate) fn unavailable(&self, model: &str, reason: &str) -> String {
        let detail = match self {
            Self::Allow(patterns) if !patterns.is_empty() => {
                "no stand-in allowed by this agent is ready"
            }
            _ => "this agent allows no stand-in",
        };
        format!("{model} is not available ({reason}) and {detail}")
    }
}

/// A concrete tier-1 subprocess capability declared in `agent.toml`. The turn
/// launches `command` (with `args`/`cwd`/`env`) as an `ocean-plugin`
/// `SubprocessPlugin` speaking JSON-RPC over stdio and folds its tools into the
/// turn's `CapabilityRegistry`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SubprocessCapability {
    /// Stable name used to namespace this capability's tools
    /// (`plugin__<name>__<tool>`). Optional in the TOML: when omitted it defaults
    /// to the `command`'s file stem (see [`SubprocessCapability::effective_name`]),
    /// so a minimal spec is just a `command`.
    #[serde(default)]
    pub name: Option<String>,
    /// The executable to launch. A relative path (including a bare filename)
    /// resolves against the agent folder — the same base-dir rule
    /// `SubprocessPlugin::launch` applies to a plugin pack's `entry`; an absolute
    /// path is used as-is.
    pub command: String,
    /// Arguments passed to `command`.
    #[serde(default)]
    pub args: Vec<String>,
    /// Real working directory for the child, resolved against the canonical
    /// agent folder when relative. `None` defaults to the agent folder. A
    /// declared path must canonicalize to an existing directory.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Explicit environment variables injected into the child. The child does
    /// not inherit the launcher's ambient environment.
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
}

impl SubprocessCapability {
    /// The name that namespaces this capability's tools: the explicit `name` if
    /// set, else the `command`'s file stem, else the raw `command`. Never empty
    /// for a non-empty `command`.
    pub fn effective_name(&self) -> String {
        match self.name.as_deref().map(str::trim) {
            None | Some("") => program_name(&self.command),
            Some(name) => name.to_string(),
        }
    }

    /// Clients that may not read the agent's file see the name of a program.
    /// `command` is one path, but some files have variables before it or arguments
    /// after it, and those can hold a key. So if `root` has no such program, only
    /// the first word counts, and of `NAME=value` only `NAME`.
    fn leave_arguments_out_of_name(&mut self, root: &Path) {
        let named = self.name.as_ref().is_some_and(|n| !n.trim().is_empty());
        let Some(first) = self.command.split_whitespace().next() else {
            return;
        };
        let program = match first.split_once('=') {
            Some((variable, _)) if !variable.contains('/') => variable,
            _ => first,
        };
        if named || program == self.command {
            return;
        }
        let exists = ["", std::env::consts::EXE_SUFFIX]
            .iter()
            .any(|suffix| root.join(format!("{}{suffix}", self.command)).is_file());
        if !exists {
            self.name = Some(program_name(program));
        }
    }

    /// The `capabilities` entry that authorizes this capability's tools.
    pub fn capability(&self) -> String {
        format!("subprocess:{}", self.effective_name())
    }
}

fn program_name(command: &str) -> String {
    let stem = Path::new(command)
        .file_stem()
        .and_then(|stem| stem.to_str());
    stem.unwrap_or(command).to_string()
}

/// A discovered skill: `skills/<name>.md`. Body is read lazily by the caller.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Skill {
    pub name: String,
    pub path: PathBuf,
}

/// A fully resolved agent definition. The product of walking one `<name>/`
/// folder under the agents root.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentDef {
    /// Identity, taken from the directory name. Never read from a file.
    pub name: String,
    pub root: PathBuf,
    pub config: AgentConfig,
    /// Contents of `instructions.md`, empty string if absent.
    pub instructions: String,
    /// `skills/*.md`, sorted by name for stable ordering.
    pub skills: Vec<Skill>,
    /// Tool allowlist entry names discovered under `tools/` (filename stems),
    /// merged with any `config.tools` by [`AgentDef::effective_tools`].
    pub tools: Vec<String>,
    /// Names of child agents under `subagents/`, resolvable with [`resolve`]
    /// against `<root>/subagents`.
    pub subagents: Vec<String>,
}

impl AgentDef {
    /// The composed system prompt for this agent: its `instructions.md`. Returns
    /// `None` when the agent authored no instructions (caller falls back to the
    /// compiled base prompt). Kept separate from `instructions` so the field can
    /// stay a plain `String` while callers get explicit emptiness semantics.
    pub fn system_prompt(&self) -> Option<&str> {
        let trimmed = self.instructions.trim();
        (!trimmed.is_empty()).then_some(trimmed)
    }

    /// Effective tool allowlist: `agent.toml` `tools` plus `tools/` filenames,
    /// de-duplicated, order-stable. `None` (no `tools` key and no `tools/`
    /// files) means "do not narrow"; `Some(empty)` (`tools = []` and no
    /// `tools/` files) means no tools at all.
    pub fn effective_tools(&self) -> Option<Vec<String>> {
        if self.config.tools.is_none() && self.tools.is_empty() {
            return None;
        }
        let mut out = self.config.tools.clone().unwrap_or_default();
        for t in &self.tools {
            if !out.contains(t) {
                out.push(t.clone());
            }
        }
        Some(out)
    }
}

/// List the agent names directly under `root` — every subdirectory that looks
/// like an agent (has `instructions.md` or `agent.toml`). Sorted, stable.
/// Returns an empty vec when `root` does not exist, so callers don't special-case
/// a missing agents dir.
pub fn discover(root: &Path) -> Vec<String> {
    let mut names = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return names;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if path.join("instructions.md").is_file() || path.join("agent.toml").is_file() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                names.push(name.to_string());
            }
        }
    }
    names.sort();
    names
}

/// Resolve a single agent by name under `root`. This is the daemon's
/// classification entry point: given the invoked agent name, walk
/// `root/<name>/` and produce its [`AgentDef`].
///
/// Errors only on genuinely malformed input — a name that escapes the root, a
/// missing folder, or an `agent.toml` that won't parse. A folder with neither
/// `instructions.md` nor `agent.toml` is treated as "not an agent" (missing).
pub fn resolve(root: &Path, name: &str) -> Result<AgentDef, ResolveError> {
    // Path-derived identity must not let a name traverse out of the root.
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err(ResolveError::InvalidName(name.to_string()));
    }
    let dir = root.join(name);
    let has_instructions = dir.join("instructions.md").is_file();
    let has_config = dir.join("agent.toml").is_file();
    if !dir.is_dir() || (!has_instructions && !has_config) {
        return Err(ResolveError::NotFound(name.to_string()));
    }

    let config = if has_config {
        let raw = fs::read_to_string(dir.join("agent.toml"))
            .map_err(|e| ResolveError::Io(dir.join("agent.toml"), e.to_string()))?;
        parse_config(&dir, name, &raw)?
    } else {
        AgentConfig::default()
    };

    let instructions = if has_instructions {
        fs::read_to_string(dir.join("instructions.md"))
            .map_err(|e| ResolveError::Io(dir.join("instructions.md"), e.to_string()))?
    } else {
        String::new()
    };

    let skills = list_stems(&dir.join("skills"), Some("md"))
        .into_iter()
        .map(|(name, path)| Skill { name, path })
        .collect();

    let tools = list_stems(&dir.join("tools"), None)
        .into_iter()
        .map(|(name, _)| name)
        .collect();

    let subagents = discover(&dir.join("subagents"));

    Ok(AgentDef {
        name: name.to_string(),
        root: dir,
        config,
        instructions,
        skills,
        tools,
        subagents,
    })
}

/// The parser quotes a value that does not fit. An agent file can hold a key for
/// one of the agent's programs, and this error reaches clients that may not read
/// the file, so it only says what was expected.
fn wrong_value(message: &str) -> Option<String> {
    ["invalid type: ", "invalid value: ", "unknown variant "]
        .iter()
        .any(|start| message.starts_with(start))
        .then(|| match message.rsplit_once(", expected ") {
            Some((_, expected)) => format!("wrong value, expected {expected}"),
            None => "wrong value".to_string(),
        })
}

/// Parse one `agent.toml`. The error is a single line, because callers put it in
/// a refusal: the line number, what is wrong and, for a misspelled key, the
/// known key closest to it.
fn parse_config(root: &Path, name: &str, raw: &str) -> Result<AgentConfig, ResolveError> {
    let mut config: AgentConfig = toml::from_str(raw).map_err(|error| {
        let message = error.message();
        let mut text = misspelled_key(message)
            .or_else(|| wrong_value(message))
            .unwrap_or_else(|| message.replace('\n', ", "));
        if let Some(span) = error.span() {
            let before = raw.bytes().take(span.start);
            let line = 1 + before.filter(|byte| *byte == b'\n').count();
            text = format!("line {line}: {text}");
        }
        ResolveError::Config(name.to_string(), text)
    })?;
    for capability in &mut config.subprocess_capabilities {
        capability.leave_arguments_out_of_name(root);
    }
    Ok(config)
}

/// Serde answers a wrong key with every known one: "unknown field `tool`,
/// expected one of `model`, `tools`". The closest is enough when there is one.
fn misspelled_key(message: &str) -> Option<String> {
    let (unknown, known) = message
        .strip_prefix("unknown field `")?
        .split_once("`, expected ")?;
    let known = known.split('`').skip(1).step_by(2);
    let nearest = *ocean_runtime::closest_names(unknown, known).first()?;
    Some(format!(
        "unknown field `{unknown}`, did you mean `{nearest}`?"
    ))
}

/// Resolve an agent exclusively from an immutable, caller-captured file map.
///
/// Keys are normalized `/`-separated paths relative to the agent directory.
/// The caller owns filesystem confinement and captures every file before this
/// function runs; parsing never reopens a pathname. This lets authorization
/// layers bind the exact bytes they hashed to the runtime profile they admit.
/// The one look at the disk is whether an unnamed program with a space or `=` in its
/// path exists, which decides its name.
pub fn resolve_snapshot(
    root: &Path,
    name: &str,
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<AgentDef, ResolveError> {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err(ResolveError::InvalidName(name.to_string()));
    }
    let has_instructions = files.contains_key("instructions.md");
    let has_config = files.contains_key("agent.toml");
    if !has_instructions && !has_config {
        return Err(ResolveError::NotFound(name.to_string()));
    }

    let config = match files.get("agent.toml") {
        Some(bytes) => {
            let raw = std::str::from_utf8(bytes)
                .map_err(|error| ResolveError::Io(root.join("agent.toml"), error.to_string()))?;
            parse_config(root, name, raw)?
        }
        None => AgentConfig::default(),
    };
    let instructions = match files.get("instructions.md") {
        Some(bytes) => std::str::from_utf8(bytes)
            .map_err(|error| ResolveError::Io(root.join("instructions.md"), error.to_string()))?
            .to_owned(),
        None => String::new(),
    };

    let skills = snapshot_stems(files, "skills", Some("md"))
        .into_iter()
        .map(|name| Skill {
            path: root.join("skills").join(format!("{name}.md")),
            name,
        })
        .collect();
    let tools = snapshot_stems(files, "tools", None);
    let mut subagents = BTreeSet::new();
    for relative in files.keys() {
        let mut components = relative.split('/');
        if components.next() != Some("subagents") {
            continue;
        }
        let Some(child) = components.next() else {
            continue;
        };
        let Some(slot) = components.next() else {
            continue;
        };
        if components.next().is_none() && matches!(slot, "instructions.md" | "agent.toml") {
            subagents.insert(child.to_string());
        }
    }

    Ok(AgentDef {
        name: name.to_string(),
        root: root.to_path_buf(),
        config,
        instructions,
        skills,
        tools,
        subagents: subagents.into_iter().collect(),
    })
}

fn snapshot_stems(
    files: &BTreeMap<String, Vec<u8>>,
    directory: &str,
    extension: Option<&str>,
) -> Vec<String> {
    let mut stems = BTreeSet::new();
    for relative in files.keys() {
        let Some((parent, file_name)) = relative.rsplit_once('/') else {
            continue;
        };
        if parent != directory {
            continue;
        }
        let path = Path::new(file_name);
        if extension.is_some_and(|expected| {
            path.extension().and_then(|value| value.to_str()) != Some(expected)
        }) {
            continue;
        }
        if let Some(stem) = path.file_stem().and_then(|value| value.to_str()) {
            stems.insert(stem.to_string());
        }
    }
    stems.into_iter().collect()
}

/// List `(stem, path)` for files directly under `dir`, optionally filtered by
/// extension. Sorted by stem. Missing dir = empty.
fn list_stems(dir: &Path, ext: Option<&str>) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if let Some(want) = ext {
            if path.extension().and_then(|e| e.to_str()) != Some(want) {
                continue;
            }
        }
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            out.push((stem.to_string(), path.clone()));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Failure modes for [`resolve`]. Distinct variants so the daemon can map a
/// bad name to 400 and a missing agent to 404.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    /// Name is empty or contains path separators / `..` (traversal guard).
    InvalidName(String),
    /// No such agent folder, or the folder has no authored slots.
    NotFound(String),
    /// `agent.toml` does not parse or has an unknown key.
    Config(String, String),
    /// Filesystem read error on an authored slot.
    Io(PathBuf, String),
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResolveError::InvalidName(n) => write!(f, "invalid agent name: {n:?}"),
            ResolveError::NotFound(n) => write!(f, "no agent {n:?} under agents root"),
            ResolveError::Config(n, e) => write!(f, "agent {n:?} agent.toml: {e}"),
            ResolveError::Io(p, e) => write!(f, "reading {}: {e}", p.display()),
        }
    }
}

impl std::error::Error for ResolveError {}

// ---------------------------------------------------------------------------
// Lint / validation
// ---------------------------------------------------------------------------

// The menu lists current models; authored configs may pin older routable ids.
fn routable_production_model(model: &str) -> bool {
    let env = ocean_providers::ProviderEnv {
        vars: BTreeMap::from([("OCEAN_MODEL".into(), model.into())]),
        ..Default::default()
    };
    ocean_providers::resolve_model_selection(&env)
        .is_ok_and(|selection| !matches!(selection.provider, ocean_providers::ProviderId::Fake))
}

/// Severity of a lint diagnostic produced by [`validate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warn,
}

impl std::fmt::Display for Severity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Severity::Error => write!(f, "error"),
            Severity::Warn => write!(f, "warn"),
        }
    }
}

/// A single lint finding from [`validate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub severity: Severity,
    /// The file or directory this finding points at, if applicable.
    pub path: Option<PathBuf>,
    /// Human-readable message explaining the problem and, where possible,
    /// how to fix it.
    pub message: String,
}

impl Diagnostic {
    fn error_at(path: PathBuf, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            path: Some(path),
            message: message.into(),
        }
    }
    fn warn_at(path: PathBuf, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warn,
            path: Some(path),
            message: message.into(),
        }
    }
}

/// The set of tool names the daemon ships as builtins today
/// (`ocean_runtime::tools::default_tools()` names). Kept as a
/// plain `HashSet` so [`validate`] can O(1)-check the agent's
/// declared allowlist without pulling in the runtime's async
/// machinery.
///
/// Update this list when `ocean_runtime::tools::mod.rs`
/// `default_tools()` gains or loses a tool.
pub fn builtin_tool_names() -> std::collections::HashSet<&'static str> {
    [
        "read",
        "write",
        "edit",
        "bash",
        "ls",
        "grep",
        "glob",
        "web_fetch",
        "web_extract",
        "todo",
        "component_render",
        "component_unmount",
        "surface_patch",
        "slack_canvas",
        "component_wait",
    ]
    .into_iter()
    .collect()
}

/// What is wrong with an entry of [`AgentConfig::capabilities`], if it cannot be
/// recognised. Providers are only known at run time, so their names pass.
fn capability_problem(entry: &str) -> Option<String> {
    let (kind, name) = entry.split_once(':').unwrap_or(("builtin", entry));
    if matches!(kind, "mcp" | "subprocess" | "device") {
        return None;
    }
    if kind != "builtin" {
        return Some(format!(
            "capability {entry:?} gives nothing: an entry is a tool name or starts \
             with \"builtin:\", \"mcp:\", \"subprocess:\" or \"device:\""
        ));
    }
    let mut known = builtin_tool_names();
    known.extend(crate::TURN_GATED_TOOL_NAMES);
    known.extend(crate::room_owned_tool_names());
    if known.contains(name) || name.starts_with("mcp__") || name.starts_with("plugin__") {
        return None;
    }
    let hint = ocean_runtime::closest_names(name, known)
        .first()
        .map(|nearest| format!("; did you mean {nearest:?}?"))
        .unwrap_or_default();
    Some(format!(
        "capability {entry:?} is not a known builtin or Room tool, so it gives nothing \
         unless something else provides that tool{hint}"
    ))
}

/// Whether a capability gives a tool in Room turns only.
fn only_for_rooms(entry: &str) -> bool {
    let name = entry.strip_prefix("builtin:").unwrap_or(entry);
    entry.starts_with("device:")
        || crate::ROOM_RESERVED_TOOL_NAMES.contains(&name)
        || crate::ROOM_TURN_TOOL_NAMES.contains(&name) && name != crate::DEVICE_ACTION_TOOL
}

/// Lint a resolved [`AgentDef`] and return all findings.
///
/// `validate` is side-effect-free: it reads skill file bodies
/// lazily to check for empty content, but never writes anything and
/// never invokes the agent.  Returns an empty `Vec` when the agent
/// folder is fully valid.
///
/// **Error** severity means the agent WILL fail or behave incorrectly at
/// invoke time (e.g. no system prompt, unrecognised model alias).
/// **Warn** severity means the agent may behave unexpectedly (e.g. unknown
/// tool name that could be a typo, blank skill, dangling subagent reference).
///
/// The caller (e.g. `ocean agents lint`) should exit non-zero when any
/// `Error`-severity diagnostic is present.
pub fn validate(def: &AgentDef) -> Vec<Diagnostic> {
    let mut diags: Vec<Diagnostic> = Vec::new();

    // --- instructions.md ---------------------------------------------------
    // A missing or blank instructions.md means the agent has no system prompt
    // at all — the daemon will fall back to the compiled base prompt, which is
    // almost certainly not what the operator intended.
    if def.system_prompt().is_none() {
        diags.push(Diagnostic::error_at(
            def.root.join("instructions.md"),
            "instructions.md is missing or empty; the agent has no system prompt \
             (create instructions.md with at least one non-whitespace line)",
        ));
    }

    // --- model alias -------------------------------------------------------
    // Validate routes, not menu membership: older pinned ids and convenience
    // aliases remain valid even when the current picker no longer lists them.
    if let Some(model) = &def.config.model {
        let known = crate::known_models();
        if !routable_production_model(model) {
            let mut known_ids: Vec<&str> = known.iter().map(|m| m.id.as_str()).collect();
            known_ids.sort_unstable();
            diags.push(Diagnostic::error_at(
                def.root.join("agent.toml"),
                format!(
                    "model {:?} is not a known Ocean alias; known models: {}",
                    model,
                    known_ids.join(", ")
                ),
            ));
        }
    }

    // --- tool allowlist ----------------------------------------------------
    // Tools listed in the allowlist but absent from the builtin registry may
    // narrow the agent unexpectedly. Warn rather than error — future sideloaded
    // tools via subprocess:/wasm: may legitimately extend the set.
    let mut builtins = builtin_tool_names();
    builtins.extend(crate::TURN_GATED_TOOL_NAMES);
    let limit = def.config.capability_limit();
    for tool in def.effective_tools().unwrap_or_default() {
        if limit
            .as_deref()
            .is_some_and(|limit| !crate::capability_authorizes_tool(limit, &tool))
        {
            diags.push(Diagnostic::warn_at(
                def.root.join("agent.toml"),
                format!(
                    "tool {tool:?} is in `tools` but not in `capabilities`, \
                     so a direct turn does not get it"
                ),
            ));
        }
        if !builtins.contains(tool.as_str()) && !crate::TURN_GATED_TOOL_NAMES.contains(&&*tool) {
            let mut names: Vec<_> = builtins.iter().copied().collect();
            names.sort_unstable();
            diags.push(Diagnostic::warn_at(
                def.root.join("agent.toml"),
                format!(
                    "tool {:?} is not a known builtin; known builtins: {}. \
                     The turn is refused if the tool is not available (e.g. from a plugin or MCP server).",
                    tool,
                    names.join(", ")
                ),
            ));
        }
    }

    // --- capabilities ------------------------------------------------------
    for entry in &def.config.capabilities {
        if let Some(problem) = capability_problem(entry) {
            diags.push(Diagnostic::warn_at(def.root.join("agent.toml"), problem));
        }
    }
    let no_tools_wanted = def.effective_tools().is_some_and(|tools| tools.is_empty());
    if limit.is_some_and(|limit| limit.iter().all(|entry| only_for_rooms(entry)))
        && !no_tools_wanted
    {
        diags.push(Diagnostic::warn_at(
            def.root.join("agent.toml"),
            "`capabilities` lists only Room and device grants, so a direct turn has no \
             tools; add entries like \"builtin:read\" for the tools it needs",
        ));
    }

    // --- yolo --------------------------------------------------------------
    if def.config.yolo == Some(true) {
        diags.push(Diagnostic::warn_at(
            def.root.join("agent.toml"),
            "`yolo = true` gives nothing: only the daemon's own permission mode \
             can skip approvals; remove the line",
        ));
    }

    // --- subagents ---------------------------------------------------------
    // A name listed in subagents/ that can't be resolved is a dangling
    // reference — the agent will fail when trying to delegate to it.
    let subagents_root = def.root.join("subagents");
    for sub_name in &def.subagents {
        if let Err(e) = resolve(&subagents_root, sub_name) {
            diags.push(Diagnostic::warn_at(
                subagents_root.join(sub_name),
                format!("subagent {sub_name:?} does not resolve: {e}"),
            ));
        }
    }

    // --- skills ------------------------------------------------------------
    // A skill file that exists but is entirely whitespace is a blank procedure
    // — the agent will see it in its skill list but get no useful content.
    for skill in &def.skills {
        match fs::read_to_string(&skill.path) {
            Ok(body) if body.trim().is_empty() => {
                diags.push(Diagnostic::warn_at(
                    skill.path.clone(),
                    format!(
                        "skill {:?} exists but is empty; add content or remove the file",
                        skill.name
                    ),
                ));
            }
            // Non-empty or unreadable (a transient IO error on a file that
            // existed at resolve time is not reported as a lint finding).
            _ => {}
        }
    }

    diags
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn manifest_fallback_validates_through_package_resolution() {
        let root = tempfile::tempdir().unwrap();
        let agent = root.path().join("fixture");
        fs::create_dir(&agent).unwrap();
        for (toml, expected) in [
            ("", None),
            (
                "fallback = 'none'",
                Some(ModelFallback::Disabled(NoModelFallback::None)),
            ),
            (
                "fallback = ['claude-opus-5-5', 'mesh/model@peer']",
                Some(ModelFallback::Allow(vec![
                    "claude-opus-5-5".into(),
                    "mesh/model@peer".into(),
                ])),
            ),
            ("fallback = []", Some(ModelFallback::Allow(vec![]))),
        ] {
            fs::write(agent.join("agent.toml"), toml).unwrap();
            assert_eq!(
                resolve(root.path(), "fixture").unwrap().config.fallback,
                expected
            );
        }
        for toml in [
            "fallback = true",
            "fallback = 'any'",
            "fallback = [42]",
            "fallback = ['ollama/']",
            "fallback = ['']",
        ] {
            fs::write(agent.join("agent.toml"), toml).unwrap();
            assert!(resolve(root.path(), "fixture").is_err(), "{toml}");
        }
    }

    fn selection(
        provider: ocean_providers::ProviderId,
        model: &str,
    ) -> ocean_providers::ModelSelection {
        ocean_providers::ModelSelection {
            provider,
            model: model.into(),
            base_url: String::new(),
            context_window: 0,
            max_output_tokens: 0,
        }
    }

    fn allow(patterns: &[&str]) -> ModelFallback {
        ModelFallback::Allow(patterns.iter().map(|p| (*p).into()).collect())
    }

    #[test]
    fn fallback_allows_bare_model_across_providers() {
        use ocean_providers::ProviderId::{Anthropic, OpenAi};
        let fallback = allow(&["gpt-5"]);
        assert!(fallback.allows(&selection(OpenAi, "gpt-5")));
        assert!(fallback.allows(&selection(Anthropic, "gpt-5")));
        assert!(!fallback.allows(&selection(OpenAi, "gpt-4")));
    }

    #[test]
    fn fallback_allows_provider_model_pattern() {
        use ocean_providers::ProviderId::{Anthropic, OpenAi};
        let fallback = allow(&["openai/gpt-5"]);
        assert!(fallback.allows(&selection(OpenAi, "gpt-5")));
        assert!(!fallback.allows(&selection(Anthropic, "gpt-5")));
        assert!(!fallback.allows(&selection(OpenAi, "gpt-4")));
    }

    #[test]
    fn fallback_allows_any_matching_pattern() {
        use ocean_providers::ProviderId::{Anthropic, OpenAi};
        let fallback = allow(&["openai/gpt-5", "claude-opus-5-5"]);
        assert!(fallback.allows(&selection(OpenAi, "gpt-5")));
        assert!(fallback.allows(&selection(Anthropic, "claude-opus-5-5")));
        assert!(!fallback.allows(&selection(Anthropic, "gpt-5")));
    }

    #[test]
    fn a_retired_model_in_the_list_allows_its_successor() {
        use ocean_providers::ProviderId::{Anthropic, MiniMax, OpenAi, OpenAiCodex};
        for (pattern, provider, model, allowed) in [
            ("openai-codex/gpt-5.6-sol", OpenAiCodex, "gpt-6.2-sol", true),
            ("gpt-5.6-sol", OpenAiCodex, "gpt-6.2-sol", true),
            ("minimax/MiniMax-M2.7", MiniMax, "MiniMax-M3.1-Flash", true),
            ("openai-codex/gpt-5.6-sol", OpenAi, "gpt-6.2-sol", false),
            // OpenAI's API still has the model itself.
            ("openai/gpt-5.6-sol", OpenAi, "gpt-6.2-sol", false),
            ("openai/gpt-5.6-sol", OpenAi, "gpt-5.6-sol", true),
            ("claude-code/opus", Anthropic, "claude-opus-5-6", false),
        ] {
            let fallback = allow(&[pattern]);
            let chosen = selection(provider, model);
            assert_eq!(fallback.allows(&chosen), allowed, "{pattern} {chosen:?}");
        }
    }

    #[test]
    fn fallback_allows_nothing_when_empty_or_disabled() {
        use ocean_providers::ProviderId::OpenAi;
        let chosen = selection(OpenAi, "gpt-5");
        assert!(!allow(&[]).allows(&chosen));
        assert!(!ModelFallback::Disabled(NoModelFallback::None).allows(&chosen));
    }

    #[test]
    fn fallback_patterns_keep_exact_entries_in_order() {
        let kept = deserialize_fallback_patterns(serde_json::json!(["gpt-5", "openai/gpt-5"]));
        assert_eq!(kept.unwrap(), vec!["gpt-5", "openai/gpt-5"]);
        let empty = deserialize_fallback_patterns(serde_json::json!([]));
        assert_eq!(empty.unwrap(), Vec::<String>::new());
    }

    #[test]
    fn fallback_patterns_reject_malformed_entries() {
        for bad in ["", "gpt 5", "gpt\t5", "a\u{7}b", "/gpt-5", "openai/"] {
            let err =
                deserialize_fallback_patterns(serde_json::json!(["gpt-5", bad])).expect_err(bad);
            assert!(
                err.to_string()
                    .contains("expected an exact fallback model or provider/model"),
                "{bad:?}: {err}"
            );
        }
    }

    #[test]
    fn fallback_patterns_reject_non_array_values() {
        assert!(deserialize_fallback_patterns(serde_json::json!("gpt-5")).is_err());
        assert!(deserialize_fallback_patterns(serde_json::json!(true)).is_err());
        assert!(deserialize_fallback_patterns(serde_json::json!({"gpt-5": 1})).is_err());
    }

    /// Build a throwaway agents tree under a unique temp dir. Returns the root.
    /// `tag` makes the path unique per test so parallel tests don't wipe each
    /// other's tree (pid alone collides — all tests share one process).
    fn scaffold(tag: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("ocean-agentdir-test-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&root);

        // agents/researcher — full shape
        let r = root.join("researcher");
        fs::create_dir_all(r.join("skills")).unwrap();
        fs::create_dir_all(r.join("tools")).unwrap();
        fs::create_dir_all(r.join("subagents")).unwrap();
        fs::write(
            r.join("agent.toml"),
            "model = \"claude-opus-5\"\n\
             description = \"deep researcher\"\n\
             tools = [\"web_search\"]\n\
             yolo = true\n",
        )
        .unwrap();
        fs::write(r.join("instructions.md"), "You are a careful researcher.\n").unwrap();
        fs::write(r.join("skills").join("summarize.md"), "# summarize\n").unwrap();
        fs::write(r.join("skills").join("cite.md"), "# cite\n").unwrap();
        fs::write(r.join("tools").join("fetch.rs"), "// fetch tool\n").unwrap();
        // a child agent
        let child = r.join("subagents").join("fact_checker");
        fs::create_dir_all(&child).unwrap();
        fs::write(child.join("instructions.md"), "Check facts.\n").unwrap();

        // agents/minimal — just instructions, no agent.toml (lazy path)
        let m = root.join("minimal");
        fs::create_dir_all(&m).unwrap();
        fs::write(m.join("instructions.md"), "Minimal agent.\n").unwrap();

        // a non-agent dir (no slots) — must be ignored by discover
        fs::create_dir_all(root.join("not_an_agent")).unwrap();

        root
    }

    #[test]
    fn discover_lists_only_real_agents() {
        let root = scaffold("discover");
        assert_eq!(discover(&root), vec!["minimal", "researcher"]);
        // missing root is empty, not an error
        assert!(discover(&root.join("nope")).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_full_agent() {
        let root = scaffold("full");
        let def = resolve(&root, "researcher").unwrap();
        assert_eq!(def.name, "researcher");
        assert_eq!(def.config.model.as_deref(), Some("claude-opus-5"));
        assert_eq!(def.config.description.as_deref(), Some("deep researcher"));
        assert_eq!(def.config.yolo, Some(true));
        assert_eq!(def.system_prompt(), Some("You are a careful researcher."));
        // skills sorted: cite, summarize
        let skill_names: Vec<_> = def.skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(skill_names, vec!["cite", "summarize"]);
        // tools merge: agent.toml web_search + tools/ fetch
        assert_eq!(def.effective_tools().unwrap(), vec!["web_search", "fetch"]);
        // nested subagent discovered
        assert_eq!(def.subagents, vec!["fact_checker"]);
        let _ = fs::remove_dir_all(&root);
    }

    /// A `[[subprocess_capability]]` table in agent.toml parses into a concrete,
    /// launchable spec. This is the tier-1 binding shape the turn constructs a
    /// SubprocessPlugin from.
    #[test]
    fn resolve_parses_subprocess_capabilities() {
        let root = std::env::temp_dir().join(format!(
            "ocean-agentdir-test-{}-subproc-cap",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("bot");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("instructions.md"), "Do stuff.\n").unwrap();
        fs::write(
            dir.join("agent.toml"),
            "description = \"has a subprocess tool\"\n\
             [[subprocess_capability]]\n\
             name = \"scrape\"\n\
             command = \"./tools/scrape\"\n\
             args = [\"--stdio\"]\n\
             cwd = \".\"\n\
             env = { API_BASE = \"https://example.test\" }\n\
             \n\
             [[subprocess_capability]]\n\
             command = \"/usr/local/bin/enrich\"\n",
        )
        .unwrap();

        let def = resolve(&root, "bot").unwrap();
        let caps = &def.config.subprocess_capabilities;
        assert_eq!(caps.len(), 2);
        assert_eq!(caps[0].effective_name(), "scrape");
        assert_eq!(caps[0].command, "./tools/scrape");
        assert_eq!(caps[0].args, vec!["--stdio"]);
        assert_eq!(caps[0].cwd.as_deref(), Some("."));
        assert_eq!(
            caps[0].env.get("API_BASE").map(String::as_str),
            Some("https://example.test")
        );
        // Second entry omits `name` → defaults to the command's file stem.
        assert!(caps[1].name.is_none());
        assert_eq!(caps[1].effective_name(), "enrich");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_capability_is_never_named_after_its_arguments() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("bot");
        for directory in ["My Tools", "tools"] {
            fs::create_dir_all(folder.join(directory)).unwrap();
        }
        for program in ["serve", "My Tools/scrape.py", "My Tools/en rich"] {
            fs::write(folder.join(program), "").unwrap();
        }
        let elsewhere = folder.join("My Tools/scrape.py");
        for (command, name) in [
            ("./serve --token=KEY", "serve"),
            ("./serve --token=a/KEY.x", "serve"),
            (" tools/serve.py\tKEY", "serve"),
            (".. KEY", ".."),
            ("/no/such/serve KEY", "serve"),
            ("./My Tools/scrape.py", "scrape"),
            (elsewhere.to_str().unwrap(), "scrape"),
            ("My Tools/en rich", "en rich"),
            ("My Tools/scrape.py KEY", "My"),
            ("TOKEN=abc ./serve", "TOKEN"),
            ("TOKEN=a/KEY.x PORT=1 ./serve KEY", "TOKEN"),
            ("AUTH=\"Bearer KEY\" ./serve", "AUTH"),
            ("./a=b/serve KEY", "serve"),
            ("TOKEN=a/KEY.x", "TOKEN"),
        ] {
            let table = |name: &str| {
                format!("[[subprocess_capability]]\n{name}command = {command:?}\n").into_bytes()
            };
            for (raw, name) in [(table(""), name), (table("name = 'search'\n"), "search")] {
                fs::write(folder.join("agent.toml"), &raw).unwrap();
                let live = resolve(root.path(), "bot").unwrap();
                let files = BTreeMap::from([("agent.toml".to_string(), raw)]);
                for agent in [live, resolve_snapshot(&folder, "bot", &files).unwrap()] {
                    let capability = &agent.config.subprocess_capabilities[0];
                    assert_eq!(capability.effective_name(), name, "{command}");
                    assert_eq!(capability.capability(), format!("subprocess:{name}"));
                }
            }
        }
    }

    #[test]
    fn unknown_keys_are_refused_with_the_nearest_known_one() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("bot");
        fs::create_dir(&folder).unwrap();
        for (config, expected) in [
            (
                "tool = []\n",
                "line 1: unknown field `tool`, did you mean `tools`?",
            ),
            (
                "description = 'x'\n\nCapabilitys = ['builtin:read']\n",
                "line 3: unknown field `Capabilitys`, did you mean `capabilities`?",
            ),
            (
                "[[subprocess_capability]]\ncommand = './serve'\narg = ['--stdio']\n",
                "line 3: unknown field `arg`, did you mean `args`?",
            ),
            (
                "permissions = 'none'\n",
                "line 1: unknown field `permissions`, expected one of `model`, `fallback`, \
                 `description`, `tools`, `capabilities`, `subprocess_capability`, `yolo`, `local_only`",
            ),
        ] {
            fs::write(folder.join("agent.toml"), config).unwrap();
            let refused = resolve(root.path(), "bot").unwrap_err();
            assert_eq!(
                refused.to_string(),
                format!("agent \"bot\" agent.toml: {expected}")
            );
            let captured = BTreeMap::from([("agent.toml".into(), config.as_bytes().to_vec())]);
            assert_eq!(resolve_snapshot(&folder, "bot", &captured), Err(refused));
        }
    }

    #[test]
    fn config_errors_are_one_line_and_leave_the_rest_of_the_file_out() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("bot");
        fs::create_dir(&folder).unwrap();
        fs::write(
            folder.join("agent.toml"),
            "description = 'x'\n[[subprocess_capability]]\ncommand = './serve'\n\
             env = { TOKEN = \"placeholder\" \n",
        )
        .unwrap();
        let text = resolve(root.path(), "bot").unwrap_err().to_string();
        assert!(
            text.starts_with("agent \"bot\" agent.toml: line 4: "),
            "{text}"
        );
        assert!(
            !text.contains('\n') && !text.contains("placeholder"),
            "{text}"
        );
        for (line, wanted) in [
            ("env = \"TOKEN=placeholder\"", "wrong value, expected a map"),
            (
                "args = \"placeholder, expected a map\"",
                "wrong value, expected a sequence",
            ),
            ("env = { TOKEN = 31337 }", "wrong value, expected a string"),
        ] {
            let raw = format!("[[subprocess_capability]]\ncommand = './serve'\n{line}\n");
            let text = parse_config(Path::new("."), "bot", &raw)
                .unwrap_err()
                .to_string();
            assert_eq!(text, format!("agent \"bot\" agent.toml: line 3: {wanted}"));
        }
    }

    #[test]
    fn capability_limit_covers_the_agents_own_subprocess_tools() {
        let parse = |config| {
            parse_config(Path::new("."), "bot", config)
                .unwrap()
                .capability_limit()
        };
        assert_eq!(parse(""), None);
        assert_eq!(parse("capabilities = []\ntools = ['read']"), None);
        assert_eq!(
            parse("[[subprocess_capability]]\ncommand = './serve'"),
            None
        );
        assert_eq!(
            parse(
                "capabilities = ['builtin:read']\n\
                 [[subprocess_capability]]\nname = 'scrape'\ncommand = './serve'"
            ),
            Some(vec!["builtin:read".into(), "subprocess:scrape".into()])
        );
    }

    #[test]
    fn resolve_minimal_agent_needs_no_config() {
        let root = scaffold("minimal");
        let def = resolve(&root, "minimal").unwrap();
        assert_eq!(def.config, AgentConfig::default());
        assert_eq!(def.system_prompt(), Some("Minimal agent."));
        assert!(def.skills.is_empty());
        assert_eq!(def.effective_tools(), None);
        fs::write(root.join("minimal/agent.toml"), "tools = []\n").unwrap();
        let declared_none = resolve(&root, "minimal").unwrap();
        assert_eq!(declared_none.effective_tools(), Some(Vec::new()));
        fs::create_dir_all(root.join("minimal/tools")).unwrap();
        fs::write(root.join("minimal/tools/read.sh"), "").unwrap();
        let from_files = resolve(&root, "minimal").unwrap();
        assert_eq!(from_files.effective_tools(), Some(vec!["read".to_string()]));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn snapshot_resolution_uses_only_captured_bytes() {
        let root = PathBuf::from("/captured/agents/builder");
        let mut files = BTreeMap::new();
        files.insert(
            "agent.toml".to_string(),
            b"model = 'claude-sonnet-4-5'\ntools = ['read']\n".to_vec(),
        );
        files.insert(
            "instructions.md".to_string(),
            b"captured instructions\n".to_vec(),
        );
        files.insert("tools/check.sh".to_string(), b"#!/bin/sh\n".to_vec());
        files.insert("skills/review.md".to_string(), b"captured skill\n".to_vec());
        files.insert(
            "subagents/worker/instructions.md".to_string(),
            b"captured worker\n".to_vec(),
        );

        let definition = resolve_snapshot(&root, "builder", &files).unwrap();

        assert_eq!(definition.root, root);
        assert_eq!(definition.system_prompt(), Some("captured instructions"));
        assert_eq!(
            definition.config.model.as_deref(),
            Some("claude-sonnet-4-5")
        );
        assert_eq!(definition.effective_tools().unwrap(), vec!["read", "check"]);
        assert_eq!(definition.skills[0].name, "review");
        assert_eq!(definition.subagents, vec!["worker"]);
    }

    #[test]
    fn resolve_rejects_traversal_and_missing() {
        let root = scaffold("reject");
        assert_eq!(
            resolve(&root, "../etc"),
            Err(ResolveError::InvalidName("../etc".into()))
        );
        assert_eq!(
            resolve(&root, "a/b"),
            Err(ResolveError::InvalidName("a/b".into()))
        );
        assert_eq!(
            resolve(&root, "not_an_agent"),
            Err(ResolveError::NotFound("not_an_agent".into()))
        );
        assert_eq!(
            resolve(&root, "ghost"),
            Err(ResolveError::NotFound("ghost".into()))
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// The shipped reference agent (docs/examples/agents/researcher) must stay a
    /// valid folder-as-agent: this resolves it for real so the example can't rot
    /// out of sync with the resolver. CARGO_MANIFEST_DIR is the crate dir; the
    /// examples live two levels up at the repo root.
    #[test]
    fn shipped_example_agent_resolves() {
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/examples/agents");
        assert!(discover(&root).contains(&"researcher".to_string()));

        let def = resolve(&root, "researcher").expect("example agent must resolve");
        // The example's model must be a REAL Ocean alias so model-honoring takes
        // effect rather than silently fail-soft to global on a typo.
        let model = def
            .config
            .model
            .as_deref()
            .expect("example declares a model");
        assert!(
            routable_production_model(model),
            "example model {model:?} must be a known Ocean alias",
        );
        assert!(def.config.description.is_some());
        assert!(def.system_prompt().is_some(), "has instructions.md");
        assert!(def
            .effective_tools()
            .unwrap()
            .contains(&"web_fetch".to_string()));
        assert!(def.skills.iter().any(|s| s.name == "summarize"));
        assert_eq!(def.subagents, vec!["fact-checker"]);

        // The declared subagent resolves too, with the required description.
        let child = resolve(&def.root.join("subagents"), "fact-checker")
            .expect("example subagent must resolve");
        assert!(
            child.config.description.is_some(),
            "subagent declares a description"
        );
        assert_eq!(validate(&def), Vec::new());
    }

    // --- validate() tests --------------------------------------------------

    /// A valid agent (researcher from scaffold) with a known model must produce
    /// zero diagnostics. The scaffold uses "web_search" and "fetch" which ARE
    /// unknown builtins — swap to a clean minimal agent for this test.
    #[test]
    fn validate_clean_agent_returns_no_diagnostics() {
        let root = std::env::temp_dir().join(format!(
            "ocean-agentdir-test-{}-validate-clean",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let agent_dir = root.join("bot");
        fs::create_dir_all(&agent_dir).unwrap();
        fs::write(
            agent_dir.join("agent.toml"),
            "model = \"claude-opus-5\"\ndescription = \"test bot\"\ntools = [\"web_fetch\"]\n",
        )
        .unwrap();
        fs::write(agent_dir.join("instructions.md"), "You are a test bot.\n").unwrap();

        let def = resolve(&root, "bot").unwrap();
        let diags = validate(&def);
        let errors: Vec<_> = diags
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .collect();
        assert!(
            errors.is_empty(),
            "clean agent must have no error diagnostics, got: {errors:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// An agent with no instructions.md (config-only) must produce an Error
    /// diagnostic pointing at instructions.md.
    #[test]
    fn validate_missing_instructions_is_error() {
        let root = std::env::temp_dir().join(format!(
            "ocean-agentdir-test-{}-validate-no-instr",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let agent_dir = root.join("bot");
        fs::create_dir_all(&agent_dir).unwrap();
        // Only agent.toml — no instructions.md.
        fs::write(
            agent_dir.join("agent.toml"),
            "model = \"claude-opus-5\"\ndescription = \"test bot\"\n",
        )
        .unwrap();

        let def = resolve(&root, "bot").unwrap();
        let diags = validate(&def);
        let errors: Vec<_> = diags
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .collect();
        assert!(
            !errors.is_empty(),
            "missing instructions.md must produce an error diagnostic"
        );
        assert!(
            errors.iter().any(|d| d.message.contains("instructions.md")),
            "error must mention instructions.md; got: {errors:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// An agent with a whitespace-only instructions.md must also produce an
    /// Error (system_prompt() returns None for whitespace).
    #[test]
    fn validate_blank_instructions_is_error() {
        let root = std::env::temp_dir().join(format!(
            "ocean-agentdir-test-{}-validate-blank-instr",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let agent_dir = root.join("bot");
        fs::create_dir_all(&agent_dir).unwrap();
        fs::write(agent_dir.join("instructions.md"), "   \n\t\n   ").unwrap();

        let def = resolve(&root, "bot").unwrap();
        let diags = validate(&def);
        let errors: Vec<_> = diags
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .collect();
        assert!(
            !errors.is_empty(),
            "blank instructions.md must produce an error diagnostic"
        );
        assert!(
            errors.iter().any(|d| d.message.contains("instructions.md")),
            "error must mention instructions.md; got: {errors:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// A bad model alias in agent.toml must produce an Error diagnostic
    /// that names the bad alias.
    #[test]
    fn production_model_validation_keeps_pinned_ids_and_rejects_test_routes() {
        for model in [
            "claude-opus-5",
            "claude-sonnet-5",
            "opus",
            "claude-opus-5-5",
        ] {
            assert!(routable_production_model(model), "{model}");
        }
        for model in ["fake", "fake-ok", "not-a-model"] {
            assert!(!routable_production_model(model), "{model}");
        }
    }

    #[test]
    fn validate_bad_model_alias_is_error() {
        let root = std::env::temp_dir().join(format!(
            "ocean-agentdir-test-{}-validate-bad-model",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let agent_dir = root.join("bot");
        fs::create_dir_all(&agent_dir).unwrap();
        fs::write(
            agent_dir.join("agent.toml"),
            "model = \"not-a-real-model-xyz\"\ndescription = \"test\"\n",
        )
        .unwrap();
        fs::write(agent_dir.join("instructions.md"), "Do stuff.\n").unwrap();

        let def = resolve(&root, "bot").unwrap();
        let diags = validate(&def);
        let errors: Vec<_> = diags
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .collect();
        assert!(
            !errors.is_empty(),
            "bad model alias must produce an error diagnostic"
        );
        assert!(
            errors
                .iter()
                .any(|d| d.message.contains("not-a-real-model-xyz")),
            "error must name the bad model; got: {errors:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// A tool name not in the builtin set must produce a Warn diagnostic
    /// that names the unknown tool.
    #[test]
    fn validate_unknown_tool_is_warn() {
        let root = std::env::temp_dir().join(format!(
            "ocean-agentdir-test-{}-validate-unknown-tool",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let agent_dir = root.join("bot");
        fs::create_dir_all(&agent_dir).unwrap();
        fs::write(
            agent_dir.join("agent.toml"),
            "model = \"claude-opus-5\"\ndescription = \"test\"\ntools = [\"not_a_real_tool\"]\n",
        )
        .unwrap();
        fs::write(agent_dir.join("instructions.md"), "Do stuff.\n").unwrap();

        let def = resolve(&root, "bot").unwrap();
        let diags = validate(&def);
        let warns: Vec<_> = diags
            .iter()
            .filter(|d| d.severity == Severity::Warn)
            .collect();
        assert!(
            !warns.is_empty(),
            "unknown tool must produce a warn diagnostic"
        );
        assert!(
            warns.iter().any(|d| d.message.contains("not_a_real_tool")),
            "warn must name the unknown tool; got: {warns:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn validate_reports_settings_that_do_nothing() {
        let findings = |config: &str| -> Vec<String> {
            let root = tempfile::tempdir().unwrap();
            let folder = root.path().join("bot");
            fs::create_dir(&folder).unwrap();
            fs::write(folder.join("instructions.md"), "Do stuff.\n").unwrap();
            fs::write(folder.join("agent.toml"), config).unwrap();
            validate(&resolve(root.path(), "bot").unwrap())
                .into_iter()
                .map(|finding| format!("{}: {}", finding.severity, finding.message))
                .collect()
        };
        let yolo = findings("yolo = true");
        assert_eq!(yolo.len(), 1, "{yolo:?}");
        assert!(yolo[0].starts_with("warn: `yolo = true` gives nothing"));
        assert!(findings("yolo = false").is_empty());

        let outside = findings("tools = ['read', 'bash']\ncapabilities = ['builtin:read']");
        assert_eq!(outside.len(), 1, "{outside:?}");
        assert!(outside[0].starts_with("warn: tool \"bash\" is in `tools` but not in"));
        assert!(findings("tools = ['read']\ncapabilities = ['read']").is_empty());

        // Entries that no tool answers to.
        for (entry, reason) in [
            ("builtin:raed", "; did you mean \"read\"?"),
            ("file_isue", "; did you mean \"file_issue\"?"),
            ("scrape_pages", "unless something else provides that tool"),
            (
                "tool:read",
                "gives nothing: an entry is a tool name or starts",
            ),
        ] {
            let found = findings(&format!("capabilities = ['builtin:edit', '{entry}']"));
            assert_eq!(found.len(), 1, "{found:?}");
            assert!(found[0].starts_with(&format!("warn: capability {entry:?} ")));
            assert!(found[0].contains(reason), "{found:?}");
        }

        // Lists that give a direct turn no tool, and lists that do.
        for rooms_only in [
            "capabilities = ['file_issue', 'room_post', 'web_fetch']",
            "capabilities = ['device:studio:status']",
            "tools = ['web_fetch']\ncapabilities = ['builtin:web_fetch']",
        ] {
            let found = findings(rooms_only);
            assert_eq!(found.len(), 1, "{found:?}");
            assert!(found[0].contains("a direct turn has no tools"), "{found:?}");
        }
        for fine in [
            "capabilities = ['file_issue', 'builtin:read']",
            "capabilities = ['room_post', 'mcp:linear']",
            "capabilities = ['room_post', 'subprocess:scrape', 'lsp', 'recall']",
            "capabilities = ['room_post']\n[[subprocess_capability]]\ncommand = 'scrape'",
            "tools = []\ncapabilities = ['room_post']",
            // A chat has it when the owner has machines.
            "tools = ['read', 'device_action']",
            "capabilities = ['device_action']",
        ] {
            assert_eq!(findings(fine), [""; 0], "{fine}");
        }
    }

    #[test]
    fn snapshot_stems_filters_directory_extension_and_nested_paths() {
        let mut files = BTreeMap::new();
        for key in [
            "top.md",
            "skills/beta.md",
            "skills/alpha.md",
            "skills/notes.txt",
            "skills/alpha.txt",
            "skills/README",
            "skills/nested/deep.md",
            "other/gamma.md",
            "a/b/one.toml",
            "a/b/two.md",
            "a/b/c/three.toml",
        ] {
            files.insert(key.to_string(), Vec::new());
        }

        assert_eq!(
            snapshot_stems(&files, "skills", Some("md")),
            vec!["alpha".to_string(), "beta".to_string()]
        );
        assert_eq!(
            snapshot_stems(&files, "skills", None),
            vec![
                "README".to_string(),
                "alpha".to_string(),
                "beta".to_string(),
                "notes".to_string(),
            ]
        );
        assert_eq!(
            snapshot_stems(&files, "a/b", Some("toml")),
            vec!["one".to_string()]
        );
        assert_eq!(
            snapshot_stems(&files, "skills/nested", Some("md")),
            vec!["deep".to_string()]
        );
        assert!(snapshot_stems(&files, "missing", Some("md")).is_empty());
    }

    #[test]
    fn builtin_tool_names_contains_expected_set() {
        let names = builtin_tool_names();
        let expected = [
            "read",
            "write",
            "edit",
            "bash",
            "ls",
            "grep",
            "glob",
            "web_fetch",
            "web_extract",
            "todo",
            "component_render",
            "component_unmount",
            "surface_patch",
            "slack_canvas",
            "component_wait",
        ];
        assert_eq!(names.len(), expected.len());
        for tool in expected {
            assert!(names.contains(tool), "missing builtin tool {tool}");
        }
        assert!(!names.contains("not_a_builtin_tool"));
    }

    #[test]
    fn builtin_tool_names_contain_every_core_tool() {
        let names = builtin_tool_names();
        for core in [
            "read",
            "write",
            "edit",
            "bash",
            "ls",
            "grep",
            "glob",
            "web_fetch",
            "web_extract",
            "todo",
            "component_render",
            "component_unmount",
            "component_wait",
            "surface_patch",
            "slack_canvas",
        ] {
            assert!(
                names.contains(core),
                "builtin_tool_names() must contain {core:?}; a drop or typo \
                 would misclassify agent.toml tool allowlists as unknown"
            );
        }
    }

    #[test]
    fn builtin_tool_names_reject_blank_and_non_builtin_entries() {
        let names = builtin_tool_names();
        assert!(
            !names.contains(""),
            "builtin_tool_names() must never hold an empty string; got: {names:?}"
        );
        assert!(
            !names.contains("plugin__factory__file_issue"),
            "plugin-namespaced tools are not builtins; got: {names:?}"
        );
    }
}
