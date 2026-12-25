//! The delete guard: Ocean's bash tool refuses to delete protected folders.
//!
//! One mistaken `rm`, `mv`, `find` or `rsync` can erase a person's logins and
//! settings, and in `skip_all` mode nobody is asked first. This guard sits
//! below the permission check, so it applies in every permission mode. It
//! guards against mistakes. It is not a sandbox or a security boundary.
//!
//! - The daemon creates a private folder with guard programs named after the
//!   five commands. Each is the daemon's own executable ([`run_if_guard`]).
//! - The bash tool puts that folder first on the command search path
//!   ([`DeleteGuard`]).
//! - A guard program checks its arguments ([`rules`]) after the shell has
//!   expanded them, then refuses or runs the real program. Command text is
//!   never parsed.
//!
//! The guard is installed once per process ([`install`]). With no guard
//! installed, as in library tests, the bash tool behaves as if this module
//! did not exist.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[cfg(unix)]
mod host;
#[cfg(not(unix))]
#[path = "delete_guard/unsupported.rs"]
mod host;
#[cfg(unix)]
mod program;
#[cfg(unix)]
mod record;
#[cfg(unix)]
pub mod rules;

#[cfg(not(unix))]
pub(crate) use host::refused_to;
pub use host::DeleteGuard;
pub(super) use host::Launch;
#[cfg(unix)]
pub use program::run_if_guard;
#[cfg(unix)]
pub(crate) use record::refused_to;

/// There is no guard program on this system.
#[cfg(not(unix))]
pub fn run_if_guard() {}

/// Set to `off` in the daemon's own environment to turn the guard off.
pub const OFF_SWITCH: &str = "OCEAN_DELETE_GUARD";

/// Names inside `<state>/ocean`.
const GUARDS: &str = "delete-guard";
const RECORD: &str = "delete-guard.jsonl";
const CLAIMS: &str = "one";

/// What a command that the guard protects has to reach in `state`, wherever it runs:
/// the folder with the guard's programs, which it only reads, and what these write.
pub fn needs(state: &Path) -> (PathBuf, [PathBuf; 2]) {
    let guards = state.join(GUARDS);
    let claims = guards.join(CLAIMS);
    (guards, [claims, state.join(RECORD)])
}

static INSTALLED: OnceLock<Arc<DeleteGuard>> = OnceLock::new();

/// Protect every bash tool in this process, and test the guard in the
/// background. Only the first call counts.
pub fn install(config: GuardConfig) -> Arc<DeleteGuard> {
    let guard = INSTALLED.get_or_init(|| DeleteGuard::new(config)).clone();
    guard.start();
    guard
}

pub(super) fn installed() -> Option<Arc<DeleteGuard>> {
    INSTALLED.get().cloned()
}

/// The state of the installed guard, for `/health`.
pub fn status() -> GuardStatus {
    INSTALLED.get().map_or_else(
        || GuardStatus {
            state: GuardState::Off,
            reason: Some("the delete guard is not installed".to_owned()),
            refusals_since_start: 0,
            last_refusal_at: None,
        },
        |guard| guard.status(),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GuardState {
    /// The first self-test has not finished.
    Starting,
    Active,
    Off,
    Unsupported,
    /// The bash tool refuses every command.
    Broken,
}

/// What `/health` says about the guard. It never contains a path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardStatus {
    pub state: GuardState,
    pub reason: Option<String>,
    pub refusals_since_start: u64,
    pub last_refusal_at: Option<String>,
}

/// What a guard needs to know about the daemon it protects.
#[derive(Debug, Clone)]
pub struct GuardConfig {
    /// The daemon's own executable.
    pub program: PathBuf,
    pub revision: String,
    /// `<state>/ocean`.
    pub state: PathBuf,
    /// Ocean's config folder.
    pub config: PathBuf,
    pub home: Option<PathBuf>,
    /// `XDG_CONFIG_HOME` and `XDG_STATE_HOME`, when the daemon has them.
    pub settings_folders: Vec<PathBuf>,
    /// `BASH_ENV`, when the daemon has one.
    pub bash_env: Option<std::ffi::OsString>,
    /// Absolute or `~/` paths from `[delete_guard]` in `ocean.toml`.
    pub protect: Vec<String>,
    pub keep_children: Vec<String>,
    /// What was wrong with those settings. No paths: `/health` shows it.
    pub problems: Vec<String>,
    pub enabled: bool,
    /// How long a broken guard waits before it tries again.
    pub retry_after: Duration,
}

impl GuardConfig {
    /// Read the rest from this process's environment.
    pub fn from_env(program: PathBuf, revision: &str, state: PathBuf, config: PathBuf) -> Self {
        let folder = |name| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        Self {
            program,
            revision: revision.to_owned(),
            state,
            config,
            home: folder("HOME"),
            settings_folders: ["XDG_CONFIG_HOME", "XDG_STATE_HOME"]
                .into_iter()
                .filter_map(folder)
                .collect(),
            bash_env: std::env::var_os("BASH_ENV").filter(|value| !value.is_empty()),
            protect: Vec::new(),
            keep_children: Vec::new(),
            problems: Vec::new(),
            enabled: !std::env::var(OFF_SWITCH)
                .is_ok_and(|value| value.trim().eq_ignore_ascii_case("off")),
            retry_after: Duration::from_secs(60),
        }
    }
}
