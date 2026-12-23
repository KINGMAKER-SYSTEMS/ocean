//! Ocean session discovery — harvested from CTRL's `sessions.rs` and stripped
//! to Ocean only. Reads session records the daemon persists under its config
//! dir (`<config>/sessions/*/*.json`, resolved the same way the daemon resolves
//! it: `OCEAN_CONFIG_DIR` → `XDG_CONFIG_HOME/ocean-rs` → `~/.config/ocean-rs`,
//! `USERPROFILE` on Windows, `./.ocean-rs` when no home resolves) and surfaces
//! the ones whose workspace/cwd falls under the current project root (main
//! checkout or a worktree beneath it).
//!
//! Pure filesystem reads, no daemon round-trip — this is the data behind the
//! left session rail.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ocean_core::{classify_session, is_interactive_session, SessionGrouping, SessionKind};

#[derive(Clone, Debug)]
pub struct Session {
    pub id: String,
    pub title: String,
    /// Directory to resume in (workspace_root, else cwd, else project root).
    pub cwd: PathBuf,
    /// "main" or the worktree folder name beneath the project root.
    pub worktree: String,
    /// Git branch stamped onto the record at session creation (daemon-side
    /// `bind_workspace`). Older records predate the field → `None`.
    pub branch: Option<String>,
    /// Client surface that created/drove the session (e.g. `"tui"`, `"factory"`).
    /// `None` means the file was written before the field existed.
    pub client_type: Option<String>,
    /// Real user entries (`is_real_message`) in the persisted transcript.
    /// Legacy records without `client_type` count as interactive only when
    /// this reaches 2 (shared `ocean_core::is_interactive_session` rule).
    pub user_messages: usize,
    pub mtime: u64, // unix seconds
    pub path: PathBuf,
}

pub fn find_session_path(id: &str) -> PathBuf {
    let base = sessions_dir();
    let Ok(buckets) = fs::read_dir(base) else {
        return PathBuf::new();
    };
    for bucket in buckets.flatten() {
        let Ok(files) = fs::read_dir(bucket.path()) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if !path.extension().is_some_and(|ext| ext == "json") {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            if json_str(value.get("session").unwrap_or(&value), "id") == Some(id) {
                return path;
            }
        }
    }
    PathBuf::new()
}

fn mtime_secs(p: &Path) -> u64 {
    fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn json_str<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(|x| x.as_str())
}

/// Filter out agent-injected context so titles reflect what the operator typed.
fn is_real_message(s: &str) -> bool {
    let t = s.trim_start();
    if t.is_empty() {
        return false;
    }
    const NOISE: [&str; 6] = [
        "<environment_context",
        "<user_instructions",
        "<cwd>",
        "# AGENTS.md",
        "<system",
        "Caveat:",
    ];
    !NOISE.iter().any(|n| t.starts_with(n))
}

/// Whether a saved row is a note from the runtime to the model: the rule of
/// `ocean_protocol::Message::is_runtime_note` for a row that is still JSON.
fn is_runtime_note(message: &serde_json::Value) -> bool {
    let Some([block]) = message["content"].as_array().map(Vec::as_slice) else {
        return false;
    };
    let text = block["text"].as_str().unwrap_or_default();
    json_str(message, "role") == Some("user")
        && text.starts_with(ocean_agent_sdk::RUNTIME_NOTE_PREFIX)
        && text.ends_with(']')
}

/// The saved user rows of a session, without the runtime's own notes.
fn user_rows(v: &serde_json::Value) -> impl Iterator<Item = &serde_json::Value> {
    v.get("messages")
        .and_then(|m| m.as_array())
        .into_iter()
        .flatten()
        .filter(|m| json_str(m, "role") == Some("user") && !is_runtime_note(m))
}

/// Count the persisted user entries whose cleaned text is a real operator
/// message; the shared interactive-session rule uses this for legacy records
/// with no `client_type`.
fn count_real_user_messages(v: &serde_json::Value) -> usize {
    user_rows(v)
        .filter(|m| is_real_message(&message_text(m)))
        .count()
}

fn trim_title(s: &str) -> String {
    let s = s.trim().replace('\n', " ");
    if s.chars().count() > 60 {
        format!("{}…", s.chars().take(59).collect::<String>())
    } else {
        s
    }
}

fn discover_ocean(root: &Path, out: &mut Vec<Session>) {
    discover_in(root, &sessions_dir(), out);
}

pub(crate) fn discover_in(root: &Path, base: &Path, out: &mut Vec<Session>) {
    walk_ocean_sessions(base, |session| {
        if let Some(session) = session_under_root(root, session) {
            if is_interactive_session(
                session.client_type.as_deref(),
                session.user_messages,
                &session.cwd.to_string_lossy(),
            ) {
                out.push(session);
            }
        }
    });
}

fn walk_ocean_sessions(base: &Path, mut visit: impl FnMut(Session)) {
    let Ok(dirs) = fs::read_dir(base) else {
        return;
    };
    for d in dirs.flatten() {
        let dir = d.path();
        if !dir.is_dir() {
            continue;
        }
        let Ok(files) = fs::read_dir(dir) else {
            continue;
        };
        for f in files.flatten() {
            let p = f.path();
            if p.extension().and_then(|x| x.to_str()) != Some("json") {
                continue;
            }
            let Ok(text) = fs::read_to_string(&p) else {
                continue;
            };
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            if let Some(session) = parse_ocean_session(&p, &v) {
                visit(session);
            }
        }
    }
}

fn parse_ocean_session(path: &Path, v: &serde_json::Value) -> Option<Session> {
    let id = json_str(v, "id")?.to_string();
    let cwd = json_str(v, "workspace_root")
        .or_else(|| json_str(v, "cwd"))
        .map(PathBuf::from)?;
    let worktree = cwd
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "main".into());
    let mtime = v
        .get("updated_ms")
        .and_then(|x| x.as_u64())
        .map(|ms| ms / 1000)
        .unwrap_or_else(|| mtime_secs(path));
    let is_user_title = json_str(v, "title_source") == Some("user");
    let title = json_str(v, "title")
        .map(str::trim)
        .filter(|t| !t.is_empty() && (is_user_title || is_real_message(t)))
        .map(trim_title)
        .or_else(|| ocean_title(v))
        .unwrap_or_else(|| {
            let model = json_str(v, "model").unwrap_or("model");
            let provider = json_str(v, "provider").unwrap_or("ocean");
            format!("{provider}/{model}")
        });
    Some(Session {
        id,
        title,
        cwd,
        worktree,
        branch: json_str(v, "git_branch").map(str::to_string),
        client_type: json_str(v, "client_type").map(str::to_string),
        user_messages: count_real_user_messages(v),
        mtime,
        path: path.to_path_buf(),
    })
}

fn session_under_root(root: &Path, mut session: Session) -> Option<Session> {
    session.worktree = worktree_label(root, &session.cwd)?;
    Some(session)
}

fn ocean_session_from_value(root: &Path, path: &Path, v: &serde_json::Value) -> Option<Session> {
    parse_ocean_session(path, v).and_then(|session| session_under_root(root, session))
}

fn ocean_title(v: &serde_json::Value) -> Option<String> {
    for m in user_rows(v) {
        if let Some(c) = m.get("content") {
            if let Some(s) = c.as_str() {
                if let Some(t) = ocean_clean_user_text(s) {
                    return Some(t);
                }
            }
            if let Some(arr) = c.as_array() {
                for b in arr {
                    if let Some(t) = json_str(b, "text") {
                        if let Some(t) = ocean_clean_user_text(t) {
                            return Some(t);
                        }
                    }
                }
            }
        }
    }
    None
}

fn ocean_clean_user_text(s: &str) -> Option<String> {
    let mut t = s.trim();
    // Strip the daemon's client tag ([TUI]/[ACP]/[?]/…) the same way resumed
    // history is cleaned. The rail preview used to leak the raw tag on
    // single-line first messages because the old check matched only a literal
    // `[TUI]` and only when a `"\n\n"` notice separator was present.
    if let Some(rest) = strip_client_tag(t) {
        t = match rest.split_once("\n\n") {
            Some((_, after_blank)) => after_blank.trim(),
            None => rest,
        };
    }
    t = t.trim_start_matches('`').trim();
    if is_real_message(t) {
        Some(trim_title(t))
    } else {
        None
    }
}

/// Returns the worktree label if `cwd` is `root` or a path under it.
fn worktree_label(root: &Path, cwd: &Path) -> Option<String> {
    if cwd == root {
        return Some("main".into());
    }
    cwd.strip_prefix(root)
        .ok()
        .map(|rel| rel.to_string_lossy().trim_start_matches('/').to_string())
}

/// Discover all Ocean sessions for `root`, sorted.
pub fn discover(root: &Path) -> Vec<Session> {
    let mut out = Vec::new();
    discover_ocean(root, &mut out);
    sort_sessions(&mut out);
    out
}

#[derive(Clone, Debug)]
pub struct ResumeDiscovery {
    pub sessions: Vec<Session>,
    pub fell_back_global: bool,
    /// Sessions the interactive-only scan left out, by kind. Empty when
    /// `include_all` is set.
    pub hidden: HiddenCounts,
}

/// Non-interactive sessions the default resume picker omits, by kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HiddenCounts {
    pub foreman: usize,
    pub factory: usize,
    pub headless: usize,
}

impl HiddenCounts {
    fn add(&mut self, kind: SessionKind) {
        match kind {
            SessionKind::Chat => {}
            SessionKind::Foreman => self.foreman += 1,
            SessionKind::Factory => self.factory += 1,
            SessionKind::Headless => self.headless += 1,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.foreman + self.factory + self.headless == 0
    }

    /// `13 foreman threads, 2,187 factory runs hidden`; `None` when nothing
    /// is hidden. Zero kinds are omitted.
    pub fn summary(&self) -> Option<String> {
        let parts: Vec<String> = [
            (self.foreman, "foreman thread", "foreman threads"),
            (self.factory, "factory run", "factory runs"),
            (self.headless, "headless run", "headless runs"),
        ]
        .into_iter()
        .filter(|(n, _, _)| *n > 0)
        .map(|(n, one, many)| format!("{} {}", group_digits(n), if n == 1 { one } else { many }))
        .collect();
        if parts.is_empty() {
            None
        } else {
            Some(format!("{} hidden", parts.join(", ")))
        }
    }
}

fn group_digits(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Display grouping for a session (`ocean_core::classify_session`).
pub fn session_grouping(session: &Session) -> SessionGrouping {
    classify_session(
        session.client_type.as_deref(),
        session.user_messages,
        &session.cwd.to_string_lossy(),
    )
}

/// Row tag for the show-all picker: `chat`, `foreman`, `factory owner/repo`
/// (or bare `factory`), `headless`.
pub fn session_row_tag(session: &Session) -> String {
    let grouping = session_grouping(session);
    match grouping.sub_group {
        Some(repo) => format!("{} {repo}", grouping.kind.as_str()),
        None => grouping.kind.as_str().to_string(),
    }
}

/// Order sessions chats -> foreman -> factory (by repo, unnamed last) ->
/// headless. The sort is stable, so each group keeps its incoming order
/// (newest first). Display only.
pub fn group_sessions(mut sessions: Vec<Session>) -> Vec<Session> {
    sessions.sort_by_cached_key(|session| {
        let grouping = session_grouping(session);
        let rank = SessionKind::ALL
            .iter()
            .position(|kind| *kind == grouping.kind)
            .unwrap_or(usize::MAX);
        (rank, grouping.sub_group.is_none(), grouping.sub_group)
    });
    sessions
}

/// Discover resumable UUID sessions for `root`, falling back to matching
/// sessions from other workspaces when `root` has none.
pub fn discover_for_resume(root: &Path, include_all: bool) -> ResumeDiscovery {
    discover_for_resume_in(root, &sessions_dir(), include_all)
}

pub(crate) fn discover_for_resume_in(
    root: &Path,
    base: &Path,
    include_all: bool,
) -> ResumeDiscovery {
    let mut scoped = Vec::new();
    let mut other = Vec::new();
    let mut scoped_hidden = HiddenCounts::default();
    let mut other_hidden = HiddenCounts::default();
    walk_ocean_sessions(base, |mut session| {
        if uuid::Uuid::parse_str(&session.id).is_err() {
            return;
        }
        let worktree = worktree_label(root, &session.cwd);
        if !include_all {
            let grouping = session_grouping(&session);
            if grouping.kind != SessionKind::Chat {
                if worktree.is_some() {
                    scoped_hidden.add(grouping.kind);
                } else {
                    other_hidden.add(grouping.kind);
                }
                return;
            }
        }
        if let Some(worktree) = worktree {
            session.worktree = worktree;
            scoped.push(session);
        } else {
            other.push(session);
        }
    });
    if !scoped.is_empty() {
        sort_sessions(&mut scoped);
        ResumeDiscovery {
            sessions: scoped,
            fell_back_global: false,
            hidden: scoped_hidden,
        }
    } else {
        sort_sessions(&mut other);
        ResumeDiscovery {
            sessions: other,
            fell_back_global: true,
            hidden: other_hidden,
        }
    }
}

/// Resolve an exact session id or unambiguous prefix across every persisted
/// Ocean workspace. Exact duplicate files choose the newest record; prefixes
/// must identify one distinct session id.
pub fn resolve(query: &str) -> Result<Session, String> {
    resolve_in(&sessions_dir(), query)
}

fn resolve_in(base: &Path, query: &str) -> Result<Session, String> {
    let query = query.trim();
    if query.is_empty() {
        return Err("session id cannot be empty".into());
    }

    let mut matches = Vec::new();
    if let Ok(dirs) = fs::read_dir(base) {
        for dir in dirs
            .flatten()
            .map(|entry| entry.path())
            .filter(|p| p.is_dir())
        {
            let Ok(files) = fs::read_dir(dir) else {
                continue;
            };
            for path in files.flatten().map(|entry| entry.path()) {
                if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                    continue;
                }
                let Ok(text) = fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
                    continue;
                };
                let Some(id) = json_str(&value, "id") else {
                    continue;
                };
                if id != query && !id.starts_with(query) {
                    continue;
                }
                let Some(root) = json_str(&value, "workspace_root")
                    .or_else(|| json_str(&value, "cwd"))
                    .map(PathBuf::from)
                else {
                    continue;
                };
                if let Some(session) = ocean_session_from_value(&root, &path, &value) {
                    matches.push(session);
                }
            }
        }
    }

    let exact = matches
        .iter()
        .filter(|session| session.id == query)
        .max_by_key(|session| session.mtime)
        .cloned();
    if let Some(session) = exact {
        return Ok(session);
    }

    matches.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| b.mtime.cmp(&a.mtime)));
    matches.dedup_by(|a, b| a.id == b.id);
    match matches.len() {
        0 => Err(format!("session not found: {query}")),
        1 => Ok(matches.remove(0)),
        _ => Err(format!(
            "session prefix '{query}' is ambiguous ({} matches)",
            matches.len()
        )),
    }
}

/// Newest interactive session for `root`.
///
/// Records qualify through the shared `ocean_core::is_interactive_session`
/// rule. The newest match whose `workspace_root` (else `cwd`) falls under
/// `root` wins; when none do, the newest interactive session anywhere in the
/// store is returned.
/// Order is `updated_ms` (file mtime in milliseconds when that field is
/// absent), then session id, then path.
pub fn latest_interactive(root: &Path) -> Option<Session> {
    latest_interactive_in(&sessions_dir(), root)
}

fn latest_interactive_in(base: &Path, root: &Path) -> Option<Session> {
    fn consider(best: &mut Option<(u64, Session)>, updated_ms: u64, session: Session) {
        let replace = match best {
            None => true,
            Some((best_ms, best_session)) => {
                (updated_ms, session.id.as_str(), session.path.as_path())
                    > (
                        *best_ms,
                        best_session.id.as_str(),
                        best_session.path.as_path(),
                    )
            }
        };
        if replace {
            *best = Some((updated_ms, session));
        }
    }

    let mut under_root: Option<(u64, Session)> = None;
    let mut anywhere: Option<(u64, Session)> = None;
    let Ok(dirs) = fs::read_dir(base) else {
        return None;
    };
    for dir in dirs
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
    {
        let Ok(files) = fs::read_dir(dir) else {
            continue;
        };
        for path in files.flatten().map(|entry| entry.path()) {
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            let Some(session_root) = json_str(&value, "workspace_root")
                .or_else(|| json_str(&value, "cwd"))
                .map(PathBuf::from)
            else {
                continue;
            };
            let Some(session) = ocean_session_from_value(&session_root, &path, &value) else {
                continue;
            };
            if !is_interactive_session(
                session.client_type.as_deref(),
                session.user_messages,
                &session.cwd.to_string_lossy(),
            ) {
                continue;
            }
            let updated_ms = value
                .get("updated_ms")
                .and_then(|ms| ms.as_u64())
                .unwrap_or_else(|| mtime_secs(&path).saturating_mul(1000));
            if worktree_label(root, &session_root).is_some() {
                consider(&mut under_root, updated_ms, session);
            } else {
                consider(&mut anywhere, updated_ms, session);
            }
        }
    }

    under_root.or(anywhere).map(|(_, session)| session)
}

/// Daemon-aligned session store: the daemon's config dir (`OCEAN_CONFIG_DIR` →
/// `XDG_CONFIG_HOME/ocean-rs` → HOME, or `USERPROFILE` on Windows →
/// `./.ocean-rs`), then `sessions`. Reads the same records the daemon writes,
/// so resume never depends on this process having `$HOME` set.
pub fn sessions_dir() -> PathBuf {
    sessions_dir_from(
        std::env::var_os("OCEAN_CONFIG_DIR").as_deref(),
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
        std::env::var_os("USERPROFILE").as_deref(),
    )
}

/// [`sessions_dir`](fn@sessions_dir) over explicit environment values, so the
/// precedence order is testable without mutating the process environment.
pub fn sessions_dir_from(
    ocean: Option<&std::ffi::OsStr>,
    xdg: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
    profile: Option<&std::ffi::OsStr>,
) -> PathBuf {
    ocean_providers::config_dir_from(ocean, xdg, home, profile)
        .unwrap_or_else(|| PathBuf::from(".ocean-rs"))
        .join("sessions")
}

pub fn sort_sessions(v: &mut [Session]) {
    v.sort_by_key(|session| std::cmp::Reverse(session.mtime));
}

/// A single display-ready user/assistant transcript message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryMsg {
    pub role: String,
    pub text: String,
}

/// Project raw persisted daemon messages through the same visible-text path as
/// native disk resume. Only `{type:"text", text:…}` blocks are shown, so
/// provider thinking blocks never become visible prose after a refresh.
pub fn history_from_messages(messages: &[serde_json::Value]) -> Vec<HistoryMsg> {
    messages
        .iter()
        .filter_map(|message| {
            let role = json_str(message, "role").unwrap_or("");
            if (role != "user" && role != "assistant") || is_runtime_note(message) {
                return None;
            }
            let text = message_text(message);
            (!text.trim().is_empty()).then(|| HistoryMsg {
                role: role.to_string(),
                text,
            })
        })
        .collect()
}

/// Validate and project the daemon's bounded public synchronization snapshot
/// into native chat history. Any private-shaped row or response-bound violation
/// rejects the entire snapshot; silently filtering it would not be fail closed.
pub fn history_from_sync_snapshot(
    snapshot: &ocean_core::SessionSyncSnapshot,
) -> Result<Vec<HistoryMsg>, String> {
    if snapshot.transcript.len() > ocean_core::SESSION_SYNC_MAX_VISIBLE_MESSAGES {
        return Err("session sync snapshot exceeded the visible-message bound".into());
    }
    let mut visible_bytes = 0usize;
    let mut history = Vec::with_capacity(snapshot.transcript.len());
    for message in &snapshot.transcript {
        if message.role != "user" && message.role != "assistant" {
            return Err("session sync snapshot contained a non-visible role".into());
        }
        if !message.images.is_empty()
            || message.tool_call_id.is_some()
            || message.tool_name.is_some()
            || message.is_error.is_some()
        {
            return Err("session sync snapshot contained private-shaped metadata".into());
        }
        visible_bytes = visible_bytes
            .checked_add(message.text.len())
            .ok_or_else(|| "session sync snapshot text bound overflowed".to_string())?;
        if visible_bytes > ocean_core::SESSION_SYNC_MAX_VISIBLE_TEXT_BYTES {
            return Err("session sync snapshot exceeded the visible-text bound".into());
        }
        let text = clean_history_text(&message.text);
        if !text.trim().is_empty() {
            history.push(HistoryMsg {
                role: message.role.clone(),
                text,
            });
        }
    }
    Ok(history)
}

/// Load a session's transcript from its JSON record. Concatenates the text of
/// each user/assistant message; tool/system noise is skipped. Used to rehydrate
/// the chat view when a session is resumed natively.
pub fn load_transcript(path: &Path) -> Vec<HistoryMsg> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    let Some(messages) = v.get("messages").and_then(|m| m.as_array()) else {
        return Vec::new();
    };
    history_from_messages(messages)
}

/// Extract the plain text of a message whose `content` is either a string or an
/// array of `{type,text}` blocks.
fn message_text(m: &serde_json::Value) -> String {
    let Some(c) = m.get("content") else {
        return String::new();
    };
    if let Some(s) = c.as_str() {
        return clean_history_text(s);
    }
    if let Some(arr) = c.as_array() {
        let mut buf = String::new();
        for b in arr {
            if matches!(json_str(b, "type"), Some(kind) if kind != "text") {
                continue;
            }
            if let Some(t) = json_str(b, "text") {
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(t);
            }
        }
        return clean_history_text(&buf);
    }
    String::new()
}

/// Client-type flags the daemon stamps onto every user turn (see
/// `ocean-agent`'s `surface_flag`, the single source of truth this mirrors:
/// `TUI`, `BRWSR`, `WEB`, `TAURI`, `GUI`, `CLI`, `VOX`, `ACP`, `SLACK`,
/// `CNVS`, `MOBL`, and `?` for an unrecognised surface). Matched
/// case-insensitively so `[tui]`/`[Tui]`/`[TUI]` are all caught.
const CLIENT_TAGS: [&str; 12] = [
    "tui", "brwsr", "web", "tauri", "gui", "cli", "vox", "acp", "slack", "cnvs", "mobl", "?",
];

/// Strip a leading client-type tag (`[TUI]`, `[ACP]`, ...) the daemon writes
/// ahead of the real prompt text, returning the text with the tag (and its
/// brackets) removed.
fn strip_client_tag(t: &str) -> Option<&str> {
    let inner = t.strip_prefix('[')?;
    let end = inner.find(']')?;
    let tag = inner[..end].to_ascii_lowercase();
    if CLIENT_TAGS.contains(&tag.as_str()) {
        Some(inner[end + 1..].trim_start())
    } else {
        None
    }
}

/// Clean a transcript line of its client-type tag. Handles both the
/// multi-line shape (tag + a one-line notice, blank line, then the real
/// body — the notice line is discarded along with the tag) and the
/// single-line shape (tag directly followed by the text on the same line,
/// nothing else to discard). The single-line shape used to leak the raw
/// `[TUI]` tag into resumed history because the old check only fired when a
/// `"\n\n"` separator was present.
fn clean_history_text(s: &str) -> String {
    let t = s.trim();
    match strip_client_tag(t) {
        Some(rest) => match rest.split_once("\n\n") {
            Some((_, after_blank)) => after_blank.trim().to_string(),
            None => rest.to_string(),
        },
        None => t.to_string(),
    }
}

/// Abbreviate `cwd` against an injected `home` directory (`~` or `~/...` with
/// `/` separators). Pure helper: takes `home` explicitly and never reads or
/// writes process `HOME`.
pub fn short_cwd(cwd: &Path, home: Option<&Path>) -> String {
    let Some(home) = home.filter(|h| !h.as_os_str().is_empty()) else {
        return cwd.display().to_string();
    };
    let Ok(rel) = cwd.strip_prefix(home) else {
        return cwd.display().to_string();
    };
    if cwd == home {
        return "~".to_string();
    }
    let mut parts = Vec::new();
    for component in rel.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy()),
            Component::CurDir => {}
            _ => return cwd.display().to_string(),
        }
    }
    if parts.is_empty() {
        "~".to_string()
    } else {
        format!("~/{}", parts.join("/"))
    }
}

/// Case-insensitive resume picker filter: empty/whitespace matches every
/// session; otherwise matches a substring of `title`, a substring of `cwd`'s
/// display string, or a prefix of `id` (mid-id fragments do not match).
pub fn matches_resume_query(session: &Session, query: &str) -> bool {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return true;
    }
    session.title.to_lowercase().contains(&needle)
        || session
            .cwd
            .display()
            .to_string()
            .to_lowercase()
            .contains(&needle)
        || session.id.to_lowercase().starts_with(&needle)
}

/// Human "2h", "3d", "now" from a unix-seconds mtime.
pub fn ago(mtime: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(mtime);
    let d = now.saturating_sub(mtime);
    if d < 60 {
        "now".into()
    } else if d < 3600 {
        format!("{}m", d / 60)
    } else if d < 86_400 {
        format!("{}h", d / 3600)
    } else if d < 7 * 86_400 {
        format!("{}d", d / 86_400)
    } else {
        format!("{}w", d / (7 * 86_400))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn is_real_message_rejects_blank_and_injected_context() {
        for message in [
            "",
            "   \n\t",
            "<environment_context>details",
            "<user_instructions>details",
            "<cwd>/repo",
            "# AGENTS.md instructions",
            "<system>details",
            "Caveat: generated output",
            "  \n\t<cwd>/repo",
        ] {
            assert!(!is_real_message(message), "{message:?}");
        }
        assert!(is_real_message("Please summarize # AGENTS.md"));
    }

    #[test]
    fn trim_title_folds_newlines_and_clips_by_character_count() {
        assert_eq!(trim_title("  first\nsecond\nthird  "), "first second third");
        for character in ["a", "界"] {
            let title = character.repeat(60);
            assert_eq!(trim_title(&title), title);
            assert_eq!(
                trim_title(&character.repeat(61)),
                format!("{}…", character.repeat(59))
            );
        }
    }

    #[test]
    fn worktree_label_only_labels_the_root_and_its_descendants() {
        let root = Path::new("/repo");
        assert_eq!(worktree_label(root, root).as_deref(), Some("main"));
        assert_eq!(
            worktree_label(root, Path::new("/repo/trees/feature")).as_deref(),
            Some("trees/feature")
        );
        assert_eq!(worktree_label(root, Path::new("/elsewhere")), None);
        assert_eq!(worktree_label(root, Path::new("/repo-other")), None);
    }

    #[test]
    fn ago_formats_bucket_boundaries_and_future_times() {
        let now = || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
        };
        for (age, expected) in [
            (59, "now"),
            (60, "1m"),
            (3_599, "59m"),
            (3_600, "1h"),
            (86_399, "23h"),
            (86_400, "1d"),
            (7 * 86_400 - 1, "6d"),
            (7 * 86_400, "1w"),
        ] {
            // Retry if the clock ticked between sampling the time and calling ago.
            loop {
                let start = now();
                let label = ago(start - age);
                if now() == start {
                    assert_eq!(label, expected, "age {age}s");
                    break;
                }
            }
        }
        assert_eq!(ago(now() + 60), "now");
    }

    #[test]
    fn strip_client_tag_removes_known_tags_and_rejects_the_rest() {
        // Known tags match case-insensitively and the text after them is
        // returned with leading whitespace trimmed.
        assert_eq!(strip_client_tag("[tui] hello"), Some("hello"));
        assert_eq!(strip_client_tag("[TUI] hello"), Some("hello"));
        assert_eq!(strip_client_tag("[ACP]   spaced body"), Some("spaced body"));
        assert_eq!(
            strip_client_tag("[?] unknown surface"),
            Some("unknown surface")
        );
        // Unknown tags, a missing leading "[" or a missing closing "]" are not
        // client tags.
        assert_eq!(strip_client_tag("[foo] x"), None);
        assert_eq!(strip_client_tag("tui] hello"), None);
        assert_eq!(strip_client_tag("hello"), None);
        assert_eq!(strip_client_tag("[tui hello"), None);
        // Only leading whitespace after the tag is trimmed.
        assert_eq!(
            strip_client_tag("[TUI]  keep trailing  "),
            Some("keep trailing  ")
        );
    }

    #[test]
    fn ocean_title_needs_a_messages_array_and_a_real_user_message() {
        // No "messages" key, or one that is not an array.
        assert_eq!(ocean_title(&json!({})), None);
        assert_eq!(ocean_title(&json!({"messages": "not an array"})), None);
        // Assistant turns are skipped; empty and injected-context user turns
        // clean to nothing, so the first real user message wins.
        let v = json!({"messages": [
            {"role": "assistant", "content": "[TUI] not a title"},
            {"role": "user", "content": ""},
            {"role": "user", "content": "<environment_context>injected"},
            {"role": "user", "content": "[TUI] fix the bug"}
        ]});
        assert_eq!(ocean_title(&v).as_deref(), Some("fix the bug"));
    }

    #[test]
    fn ocean_title_reads_string_and_block_array_content() {
        let stringy = json!({"messages": [{"role": "user", "content": "hello world"}]});
        assert_eq!(ocean_title(&stringy).as_deref(), Some("hello world"));

        let blocks = json!({"messages": [{"role": "user", "content": [
            {"type": "text", "text": "[TUI] check this"},
            {"type": "image"}
        ]}]});
        assert_eq!(ocean_title(&blocks).as_deref(), Some("check this"));

        // All-empty user messages leave no title.
        let empty = json!({"messages": [
            {"role": "user", "content": ""},
            {"role": "assistant", "content": "answer"}
        ]});
        assert_eq!(ocean_title(&empty), None);
    }

    #[test]
    fn a_runtime_note_is_never_shown_counted_or_used_as_a_title() {
        let row = |role: &str, text: &str| json!({"role": role, "content": [{"type": "text", "text": text}]});
        let note = format!("{}3 more rounds.]", ocean_agent_sdk::RUNTIME_NOTE_PREFIX);
        let question = format!("{note} What does this mean?");
        let session = json!({"messages": [
            row("user", &note),
            row("user", &format!("[TUI] {question}")),
            row("assistant", &note)
        ]});
        assert_eq!(count_real_user_messages(&session), 1);
        assert_eq!(ocean_title(&session).as_deref(), Some(question.as_str()));
        let shown: Vec<_> = history_from_messages(session["messages"].as_array().unwrap())
            .into_iter()
            .map(|message| (message.role, message.text))
            .collect();
        assert_eq!(
            shown,
            [
                ("user".to_string(), question),
                ("assistant".to_string(), note)
            ]
        );
    }

    #[test]
    fn message_text_cleans_strings_and_joins_only_text_blocks() {
        // No content at all.
        assert_eq!(message_text(&json!({"role": "user"})), "");
        // String content is cleaned like clean_history_text: the client tag is
        // stripped and a notice line before a blank line is discarded.
        assert_eq!(
            message_text(&json!({"role": "user", "content": "[TUI] hello there"})),
            "hello there"
        );
        assert_eq!(
            message_text(&json!({
                "role": "user",
                "content": "[ACP] one-line notice\n\nreal body"
            })),
            "real body"
        );
        // Array content joins only text blocks; tool_use/image blocks are skipped.
        let m = json!({"role": "assistant", "content": [
            {"type": "text", "text": "first line"},
            {"type": "tool_use", "id": "t1", "name": "bash"},
            {"type": "image", "source": {}},
            {"type": "text", "text": "second line"}
        ]});
        assert_eq!(message_text(&m), "first line\nsecond line");
    }

    fn resolver_fixture(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ocean-tui-resolver-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("bucket")).expect("create resolver fixture");
        dir
    }

    fn write_session(base: &Path, file: &str, id: &str, updated_ms: u64, title: &str) {
        let workspace = base.join("workspace");
        let value = json!({
            "id": id,
            "updated_ms": updated_ms,
            "model": "fake-ok",
            "provider": "fake",
            "workspace_root": workspace,
            "cwd": workspace,
            "messages": [
                {"role": "user", "content": [{ "type": "text", "text": title }]},
                {"role": "user", "content": [{ "type": "text", "text": "follow-up" }]}
            ]
        });
        fs::write(
            base.join("bucket").join(file),
            serde_json::to_vec(&value).expect("encode session"),
        )
        .expect("write session");
    }

    #[allow(clippy::too_many_arguments)]
    fn write_client_session(
        base: &Path,
        file: &str,
        id: &str,
        updated_ms: Option<u64>,
        workspace: Option<&Path>,
        cwd: Option<&Path>,
        client_type: Option<&str>,
        title: &str,
    ) {
        let mut value = json!({
            "id": id,
            "model": "fake-ok",
            "provider": "fake",
            "messages": [{
                "role": "user",
                "content": [{ "type": "text", "text": title }]
            }]
        });
        if let Some(ms) = updated_ms {
            value["updated_ms"] = json!(ms);
        }
        if let Some(path) = workspace {
            value["workspace_root"] = json!(path);
        }
        if let Some(path) = cwd {
            value["cwd"] = json!(path);
        }
        if let Some(kind) = client_type {
            value["client_type"] = json!(kind);
        }
        fs::write(
            base.join("bucket").join(file),
            serde_json::to_vec(&value).expect("encode session"),
        )
        .expect("write session");
    }

    #[test]
    fn resolver_prefers_newest_exact_duplicate() {
        let base = resolver_fixture("exact");
        let id = "a1111111-1111-4111-8111-111111111111";
        write_session(&base, "old.json", id, 1_000, "old");
        write_session(&base, "new.json", id, 2_000, "new");

        let resolved = resolve_in(&base, id).expect("resolve exact duplicate");
        assert_eq!(resolved.title, "new");
        assert_eq!(resolved.mtime, 2);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn resolver_accepts_unique_prefix_and_rejects_ambiguous_or_missing() {
        let base = resolver_fixture("prefix");
        write_session(
            &base,
            "one.json",
            "a1111111-1111-4111-8111-111111111111",
            1_000,
            "one",
        );
        write_session(
            &base,
            "two.json",
            "a2222222-2222-4222-8222-222222222222",
            1_000,
            "two",
        );

        assert_eq!(resolve_in(&base, "a111").unwrap().title, "one");
        assert!(resolve_in(&base, "a").unwrap_err().contains("ambiguous"));
        assert!(resolve_in(&base, "missing")
            .unwrap_err()
            .contains("not found"));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn resolver_latest_interactive_prefers_newest_tui_in_root() {
        let base = resolver_fixture("latest-root");
        let root = base.join("project");
        let worktree = root.join("trees").join("feature");
        let nested = root.join("nested");
        let elsewhere = base.join("elsewhere");
        // Same-second stamps: a seconds-only rank would tie and keep zzz-main.
        write_client_session(
            &base,
            "main.json",
            "zzz-main",
            Some(5_000),
            Some(&root),
            Some(&root),
            Some("tui"),
            "older in root",
        );
        write_client_session(
            &base,
            "worktree.json",
            "aaa-worktree",
            Some(5_001),
            Some(&worktree),
            Some(&worktree),
            Some("tui"),
            "worktree",
        );
        write_client_session(
            &base,
            "cwd.json",
            "mmm-cwd",
            Some(5_002),
            None,
            Some(&nested),
            Some("tui"),
            "cwd only",
        );
        write_client_session(
            &base,
            "other.json",
            "other-new",
            Some(9_000),
            Some(&elsewhere),
            Some(&elsewhere),
            Some("tui"),
            "newer elsewhere",
        );

        let resolved = latest_interactive_in(&base, &root).expect("tui under root");
        assert_eq!(resolved.id, "mmm-cwd");
        assert_eq!(resolved.title, "cwd only");
        assert_eq!(resolved.cwd, nested);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn resolver_latest_interactive_falls_back_when_root_has_no_tui() {
        let base = resolver_fixture("latest-fallback");
        let root = base.join("project");
        let older_workspace = base.join("workspace-a");
        let newer_workspace = base.join("workspace-b");
        write_client_session(
            &base,
            "root-factory.json",
            "root-factory",
            Some(9_000),
            Some(&root),
            Some(&root),
            Some("factory"),
            "factory in root",
        );
        write_client_session(
            &base,
            "older.json",
            "zzz-older",
            Some(4_000),
            Some(&older_workspace),
            Some(&older_workspace),
            Some("tui"),
            "older elsewhere",
        );
        write_client_session(
            &base,
            "newer.json",
            "aaa-newer",
            Some(4_001),
            Some(&newer_workspace),
            Some(&newer_workspace),
            Some("tui"),
            "newer elsewhere",
        );

        let resolved = latest_interactive_in(&base, &root).expect("fallback tui");
        assert_eq!(resolved.id, "aaa-newer");
        assert_eq!(resolved.title, "newer elsewhere");
        assert_eq!(resolved.cwd, newer_workspace);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn resolver_latest_interactive_skips_non_tui_sessions() {
        let base = resolver_fixture("latest-skip");
        let root = base.join("project");
        for (index, kind) in [
            "factory",
            "factory-console",
            "agentsworld/worker",
            "ocean-subagent",
            "ocean-daemon-restart",
            "room",
            "",
        ]
        .into_iter()
        .enumerate()
        {
            write_client_session(
                &base,
                &format!("rejected-{index}.json"),
                &format!("rejected-{index}"),
                Some(10_000 + index as u64),
                Some(&root),
                Some(&root),
                Some(kind),
                kind,
            );
        }
        write_client_session(
            &base,
            "legacy.json",
            "legacy",
            Some(50_000),
            Some(&root),
            Some(&root),
            None,
            "missing client_type",
        );
        write_client_session(
            &base,
            "tui.json",
            "the-tui",
            Some(1_000),
            Some(&root),
            Some(&root),
            Some("tui"),
            "interactive",
        );

        let resolved = latest_interactive_in(&base, &root).expect("only the tui session");
        assert_eq!(resolved.id, "the-tui");
        assert_eq!(resolved.title, "interactive");
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn resolver_latest_interactive_accepts_every_allow_listed_surface() {
        let base = resolver_fixture("latest-allow");
        let root = base.join("project");
        for (index, kind) in [
            "cli",
            "surface-web",
            "surface-tauri",
            "surface-extension",
            "surface-mobile",
            "surface-canvas",
            "surface-slack",
            "leo-voice",
            "acp-zed",
        ]
        .into_iter()
        .enumerate()
        {
            write_client_session(
                &base,
                &format!("allowed-{index}.json"),
                &format!("allowed-{index}"),
                Some(1_000 + index as u64),
                Some(&root),
                Some(&root),
                Some(kind),
                kind,
            );
        }
        // Each allow-listed surface qualifies; the newest stamp wins.
        let resolved = latest_interactive_in(&base, &root).expect("allow-listed surfaces");
        assert_eq!(resolved.id, "allowed-8");
        assert_eq!(resolved.client_type.as_deref(), Some("acp-zed"));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn resolver_latest_interactive_returns_none_without_an_interactive_session() {
        let base = resolver_fixture("latest-none");
        let root = base.join("project");
        write_client_session(
            &base,
            "factory.json",
            "factory-only",
            Some(5_000),
            Some(&root),
            Some(&root),
            Some("factory"),
            "factory only",
        );
        // Legacy record with a single real user message stays headless.
        write_client_session(
            &base,
            "legacy.json",
            "legacy",
            Some(6_000),
            Some(&root),
            Some(&root),
            None,
            "legacy",
        );
        write_client_session(
            &base,
            "unrooted.json",
            "unrooted",
            Some(7_000),
            None,
            None,
            Some("tui"),
            "no workspace",
        );
        fs::write(base.join("bucket").join("note.txt"), b"nope").expect("write note");
        fs::write(base.join("bucket").join("bad.json"), b"{").expect("write bad json");

        assert!(latest_interactive_in(&base, &root).is_none());
        let _ = fs::remove_dir_all(&base);

        let empty = resolver_fixture("latest-empty");
        assert!(latest_interactive_in(&empty, &root).is_none());
        let _ = fs::remove_dir_all(empty);
    }

    #[test]
    fn resolver_latest_interactive_orders_by_updated_ms_then_id() {
        let ties = resolver_fixture("latest-tie");
        let root = ties.join("project");
        write_client_session(
            &ties,
            "lower.json",
            "aaa",
            Some(8_000),
            Some(&root),
            Some(&root),
            Some("tui"),
            "lower id",
        );
        write_client_session(
            &ties,
            "higher.json",
            "zzz",
            Some(8_000),
            Some(&root),
            Some(&root),
            Some("tui"),
            "higher id",
        );
        let resolved = latest_interactive_in(&ties, &root).expect("tie breaks on id");
        assert_eq!(resolved.id, "zzz");
        let _ = fs::remove_dir_all(ties);

        let stamped = resolver_fixture("latest-mtime");
        let stamped_root = stamped.join("project");
        // Greater id and a later write must not beat an explicit future stamp,
        // and a missing stamp must beat updated_ms of 1 even with a lesser id.
        write_client_session(
            &stamped,
            "future.json",
            "aaa-future",
            Some(9_000_000_000_000),
            Some(&stamped_root),
            Some(&stamped_root),
            Some("tui"),
            "future",
        );
        write_client_session(
            &stamped,
            "disk.json",
            "zzz-disk",
            None,
            Some(&stamped_root),
            Some(&stamped_root),
            Some("tui"),
            "from mtime",
        );
        let resolved = latest_interactive_in(&stamped, &stamped_root).expect("stamp wins");
        assert_eq!(resolved.id, "aaa-future");
        let _ = fs::remove_dir_all(&stamped);

        let disk = resolver_fixture("latest-disk");
        let disk_root = disk.join("project");
        write_client_session(
            &disk,
            "disk.json",
            "aaa-disk",
            None,
            Some(&disk_root),
            Some(&disk_root),
            Some("tui"),
            "from mtime",
        );
        write_client_session(
            &disk,
            "ancient.json",
            "zzz-ancient",
            Some(1),
            Some(&disk_root),
            Some(&disk_root),
            Some("tui"),
            "ancient",
        );
        let resolved = latest_interactive_in(&disk, &disk_root).expect("mtime wins");
        assert_eq!(resolved.id, "aaa-disk");
        let _ = fs::remove_dir_all(disk);
    }

    #[test]
    fn parses_ocean_session_summary() {
        let root = PathBuf::from("/tmp/ocean-tui-root");
        let v = json!({
            "id": "7f99e2ec-2d8e-44d4-b61c-8c4d40bd850b",
            "updated_ms": 1781151304817u64,
            "model": "deepseek-v4-flash",
            "provider": "deepseek",
            "workspace_root": "/tmp/ocean-tui-root",
            "cwd": "/tmp/ocean-tui-root",
            "git_branch": "feat/sessions",
            "messages": [{
                "role": "user",
                "content": [{ "type": "text", "text": "[TUI] PM room.\n\n```make sessions visible" }]
            }]
        });
        let s = ocean_session_from_value(&root, Path::new("/tmp/s.json"), &v)
            .expect("ocean session should match project root");
        assert_eq!(s.worktree, "main");
        assert_eq!(s.branch.as_deref(), Some("feat/sessions"));
        assert_eq!(s.title, "make sessions visible");
        assert_eq!(s.mtime, 1_781_151_304);
    }

    #[test]
    fn rail_title_strips_single_line_client_tags() {
        // The rail preview leaked the raw tag on single-line first messages
        // ([TUI]/[ACP]/[?]/…) because the old cleaner needed a "\n\n" separator.
        assert_eq!(
            ocean_clean_user_text("[TUI] hey there").as_deref(),
            Some("hey there")
        );
        assert_eq!(ocean_clean_user_text("[ACP] hey").as_deref(), Some("hey"));
        assert_eq!(
            ocean_clean_user_text("[?] say pong").as_deref(),
            Some("say pong")
        );
        // Case-insensitive, and the multi-line notice shape still resolves to body.
        assert_eq!(
            ocean_clean_user_text("[tui] notice\n\nreal body").as_deref(),
            Some("real body")
        );
        // An untagged message is untouched.
        assert_eq!(
            ocean_clean_user_text("plain message").as_deref(),
            Some("plain message")
        );
    }

    /// Defect: desktop-app sessions (`surface-tauri` → `[TAURI]`) showed the
    /// raw tag in the rail because `CLIENT_TAGS` lacked `tauri`. Every flag
    /// `ocean-agent::surface_flag` can emit must strip from both the rail title
    /// and resumed history — keep this list in step with that taxonomy.
    #[test]
    fn rail_title_strips_every_surface_flag_including_tauri() {
        for tag in [
            "TUI", "BRWSR", "WEB", "TAURI", "GUI", "CLI", "VOX", "ACP", "SLACK", "CNVS", "MOBL",
        ] {
            assert_eq!(
                ocean_clean_user_text(&format!("[{tag}] fix the session bug")).as_deref(),
                Some("fix the session bug"),
                "rail title kept the [{tag}] tag"
            );
            assert_eq!(
                ocean_clean_user_text(&format!("[{tag}] notice\n\nreal body")).as_deref(),
                Some("real body"),
                "rail title mishandled the multi-line [{tag}] shape"
            );
        }
        assert_eq!(
            ocean_clean_user_text("[tauri] lower case desktop turn").as_deref(),
            Some("lower case desktop turn")
        );
    }

    #[test]
    fn ignores_sessions_outside_the_project_root() {
        let root = PathBuf::from("/tmp/project-a");
        let v = json!({ "id": "x", "workspace_root": "/tmp/project-b", "messages": [] });
        assert!(ocean_session_from_value(&root, Path::new("/tmp/s.json"), &v).is_none());
    }

    /// Precedence is proved through injected values, never by mutating the
    /// process environment: `HOME` is read concurrently by unlocked tests in
    /// this binary (`app::tests::cd_expands_a_leading_tilde_against_home`,
    /// `daemon_boot`, `offshore`), and the default multi-threaded runner would
    /// let a set/restore race them.
    fn os(text: String) -> std::ffi::OsString {
        std::ffi::OsString::from(text)
    }

    fn fixture_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "ocean-tui-config-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ))
    }

    /// Defect: discovery and `ocean <session-id>` resolve read
    /// `$HOME/.config/ocean-rs/sessions` directly, so a daemon launched with
    /// `OCEAN_CONFIG_DIR` or `XDG_CONFIG_HOME` set (the common case for a
    /// second profile or a service account) had sessions the TUI could not
    /// see — "session not found", or another profile's list. The TUI must read
    /// the same store the daemon writes, through the shared resolver.
    #[test]
    fn sessions_dir_follows_the_daemon_config_dir_resolution() {
        use std::ffi::OsStr;
        // Native absolute paths: on Windows the resolver accepts only a
        // `Path::is_absolute()` HOME (drive prefix + root), so a rooted
        // `/fixture/home` literal would be skipped there in favour of
        // `USERPROFILE`. `std::env::temp_dir()` is absolute on every platform.
        let fixture = fixture_dir("precedence");
        let text = |tail: &str| fixture.join(tail).to_string_lossy().into_owned();
        let profile = os(text("ocean-profile"));
        let xdg = os(text("xdg"));
        let home = os(text("home"));
        let other_profile = os(text("other-profile"));
        let none: Option<&OsStr> = None;

        assert_eq!(
            sessions_dir_from(
                Some(&profile),
                Some(&xdg),
                Some(&home),
                Some(&other_profile)
            ),
            PathBuf::from(&profile).join("sessions"),
            "OCEAN_CONFIG_DIR wins over XDG and HOME"
        );
        assert_eq!(
            sessions_dir_from(none, Some(&xdg), Some(&home), Some(&other_profile)),
            PathBuf::from(&xdg).join("ocean-rs").join("sessions"),
            "XDG_CONFIG_HOME wins over HOME"
        );
        // USERPROFILE is pinned to a different absolute directory rather than
        // omitted: an absolute HOME keeps the historical default on every
        // platform instead of the runner's real profile deciding the path.
        assert_eq!(
            sessions_dir_from(none, none, Some(&home), Some(&other_profile)),
            PathBuf::from(&home)
                .join(".config")
                .join("ocean-rs")
                .join("sessions"),
            "an absolute HOME keeps the historical default"
        );

        // No home at all: the daemon's `./.ocean-rs` fallback, never the
        // relative `.config/ocean-rs/sessions` the old `HOME` join produced.
        assert_eq!(
            sessions_dir_from(none, none, none, none),
            PathBuf::from(".ocean-rs/sessions")
        );
    }

    /// Unix only: `USERPROFILE` is a Windows selection input. A profile
    /// directory must never override the default on Unix, and with no HOME
    /// there is no home fallback at all even if USERPROFILE is set.
    #[cfg(not(windows))]
    #[test]
    fn unix_sessions_dir_ignores_userprofile() {
        use std::ffi::OsStr;
        let profile = os(std::env::temp_dir()
            .join("ocean-tui-config-profile")
            .to_string_lossy()
            .into_owned());
        let none: Option<&OsStr> = None;
        assert_eq!(
            sessions_dir_from(none, None, None, Some(&profile)),
            PathBuf::from(".ocean-rs/sessions"),
            "USERPROFILE is a Windows-only input on Unix"
        );
    }

    /// Windows only: the resolver refuses a HOME that is rooted but not
    /// absolute (`Path::is_absolute()` needs a drive prefix), so such a HOME
    /// yields to `USERPROFILE` rather than being selected.
    #[cfg(windows)]
    #[test]
    fn windows_sessions_dir_falls_back_to_userprofile_without_an_absolute_home() {
        let profile = std::env::temp_dir()
            .join("ocean-tui-config-windows-profile")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            sessions_dir_from(
                None,
                None,
                Some(std::ffi::OsStr::new("/fixture/home")),
                Some(std::ffi::OsStr::new(&profile))
            ),
            PathBuf::from(&profile)
                .join(".config")
                .join("ocean-rs")
                .join("sessions"),
            "a rooted-but-not-absolute HOME yields to USERPROFILE"
        );
    }

    /// End to end through the store readers: a session the daemon wrote under
    /// an `OCEAN_CONFIG_DIR` profile is found by the picker's directory scan
    /// and by `ocean <session-id>`'s resolver, with the desktop `[TAURI]` tag
    /// stripped from the rail title. Both read the directory the shared
    /// resolver picks for that profile; the process environment is untouched.
    #[test]
    fn discover_and_resolve_read_the_config_dir_the_daemon_uses() {
        let root = fixture_dir("root");
        fs::create_dir_all(&root).expect("create project root");
        let profile = os(root.join("profile").to_string_lossy().into_owned());
        let base = sessions_dir_from(Some(&profile), None, None, None);
        assert_eq!(base, root.join("profile").join("sessions"));
        fs::create_dir_all(base.join("bucket")).expect("create session bucket");
        write_session(
            &base,
            "desktop.json",
            "b1111111-1111-4111-8111-111111111111",
            1_000,
            "[TAURI] fix the resume picker",
        );

        let mut found = Vec::new();
        discover_in(&root, &base, &mut found);
        sort_sessions(&mut found);
        assert_eq!(found.len(), 1, "picker missed the profile's session");
        assert_eq!(found[0].title, "fix the resume picker");
        let resolved = resolve_in(&base, "b1111111").expect("resolve reads the same store");
        assert_eq!(resolved.id, "b1111111-1111-4111-8111-111111111111");
        assert_eq!(resolved.title, "fix the resume picker");

        let _ = fs::remove_dir_all(&root);
    }

    /// Defect 4: the `[TUI]` client-type tag must be stripped from
    /// single-line resumed history entries too, not just multi-line ones
    /// (which already worked via the `"\n\n"` separator check).
    #[test]
    fn clean_history_text_strips_tag_from_single_line_entry() {
        assert_eq!(clean_history_text("[TUI] hello there"), "hello there");
        // Case-insensitive, and other bracketed client-type tags the daemon
        // may emit (see `ocean-agent::surface_flag`) are stripped the same way.
        assert_eq!(clean_history_text("[tui] hello there"), "hello there");
        assert_eq!(clean_history_text("[ACP] fix the bug"), "fix the bug");
        assert_eq!(clean_history_text("[WEB] ship it"), "ship it");
        // Multi-line shape (tag + notice line, blank line, then body) keeps
        // working exactly as before.
        assert_eq!(
            clean_history_text("[TUI] PM room.\n\nmake sessions visible"),
            "make sessions visible"
        );
        // Untagged text is left untouched.
        assert_eq!(clean_history_text("no tag here"), "no tag here");
    }

    /// Defect: turns the desktop app starts are stamped `[TAURI]`, and that tag
    /// leaked into resumed history because it was missing from `CLIENT_TAGS`.
    /// Every flag `ocean-agent::surface_flag` can emit must strip.
    #[test]
    fn clean_history_text_strips_every_surface_flag_including_tauri() {
        for tag in [
            "TUI", "BRWSR", "WEB", "TAURI", "GUI", "CLI", "VOX", "ACP", "SLACK", "CNVS", "MOBL",
        ] {
            assert_eq!(
                clean_history_text(&format!("[{tag}] desktop turn")),
                "desktop turn",
                "history kept the [{tag}] tag"
            );
            assert_eq!(
                clean_history_text(&format!("[{tag}] notice\n\nreal body")),
                "real body",
                "history mishandled the multi-line [{tag}] shape"
            );
        }
        assert_eq!(clean_history_text("[tauri] lower case"), "lower case");
        // A user's own bracketed token is not a surface flag and must survive.
        assert_eq!(clean_history_text("[TODO] not a flag"), "[TODO] not a flag");
    }

    #[test]
    fn daemon_transcript_refresh_matches_native_history_projection() {
        let messages = vec![
            json!({"role":"user","content":"[TUI] hello again"}),
            json!({"role":"tool","content":[{"type":"text","text":"private tool output"}]}),
            json!({
                "role":"assistant",
                "content":[
                    {"type":"thinking","thinking":"hidden chain of thought"},
                    {"type":"thinking","text":"also hidden even with a text-shaped field"},
                    {"type":"text","text":"compacted summary"}
                ]
            }),
        ];

        assert_eq!(
            history_from_messages(&messages),
            vec![
                HistoryMsg {
                    role: "user".into(),
                    text: "hello again".into(),
                },
                HistoryMsg {
                    role: "assistant".into(),
                    text: "compacted summary".into(),
                },
            ]
        );
    }

    #[test]
    fn synchronized_snapshot_projection_is_visible_text_only_and_strips_client_tag() {
        let entry = |role: &str, text: &str| ocean_core::SessionTranscriptEntry {
            role: role.into(),
            timestamp_ms: None,
            text: text.into(),
            images: Vec::new(),
            tool_call_id: None,
            tool_name: None,
            is_error: None,
        };
        let mut snapshot = ocean_core::SessionSyncSnapshot {
            session_id: uuid::Uuid::nil(),
            model: "test".into(),
            provider: "fake".into(),
            config_revision: 0,
            transcript: vec![
                entry("user", "[TUI] hello"),
                entry("assistant", "visible answer"),
            ],
            truncated_messages: 2,
            truncated_text_bytes: 0,
        };

        assert_eq!(
            history_from_sync_snapshot(&snapshot).expect("valid public snapshot"),
            vec![
                HistoryMsg {
                    role: "user".into(),
                    text: "hello".into(),
                },
                HistoryMsg {
                    role: "assistant".into(),
                    text: "visible answer".into(),
                },
            ]
        );

        snapshot
            .transcript
            .push(entry("tool", "private tool output"));
        assert!(history_from_sync_snapshot(&snapshot).is_err());
        snapshot.transcript.pop();
        snapshot.transcript[0].images.push(ocean_core::ImageMeta {
            mime_type: "image/png".into(),
        });
        assert!(history_from_sync_snapshot(&snapshot).is_err());

        snapshot.transcript = (0..=ocean_core::SESSION_SYNC_MAX_VISIBLE_MESSAGES)
            .map(|_| entry("user", "x"))
            .collect();
        assert!(history_from_sync_snapshot(&snapshot).is_err());
        snapshot.transcript = vec![entry(
            "assistant",
            &"x".repeat(ocean_core::SESSION_SYNC_MAX_VISIBLE_TEXT_BYTES + 1),
        )];
        assert!(history_from_sync_snapshot(&snapshot).is_err());
    }

    #[test]
    fn load_transcript_strips_tag_from_single_line_history_message() {
        let dir = std::env::temp_dir().join(format!(
            "ocean-tui-sessions-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("session.json");
        let v = json!({
            "id": "x",
            "messages": [{
                "role": "user",
                "content": "[TUI] hello there"
            }]
        });
        fs::write(&path, v.to_string()).expect("write fixture");

        let hist = load_transcript(&path);
        assert_eq!(hist.len(), 1);
        assert_eq!(hist[0].role, "user");
        assert_eq!(hist[0].text, "hello there");
        assert!(!hist[0].text.contains("[TUI]"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn is_interactive_session_allow_lists_human_surfaces_and_counts_legacy_user_messages() {
        // Legacy records (no client_type) are interactive only with 2+ real
        // user messages (0/1 stay headless).
        assert!(!is_interactive_session(None, 0, "/tmp/project"));
        assert!(!is_interactive_session(None, 1, "/tmp/project"));
        assert!(is_interactive_session(None, 2, "/tmp/project"));
        for client in [
            "tui",
            "surface-web",
            "surface-tauri",
            "surface-extension",
            "surface-mobile",
            "surface-canvas",
            "surface-slack",
            "cli",
            "leo-voice",
            "acp-zed",
        ] {
            assert!(
                is_interactive_session(Some(client), 0, "/tmp/project"),
                "expected interactive client {client:?} to be allowed"
            );
        }
        for client in [
            "factory",
            "factory-console",
            "agentsworld/worker",
            "agentsworld/lead",
            "ocean-subagent",
            "ocean-daemon-restart",
            "unknown-client",
            "",
        ] {
            assert!(
                !is_interactive_session(Some(client), 2, "/tmp/project"),
                "expected non-interactive client {client:?} to be hidden"
            );
        }
    }

    #[test]
    fn is_interactive_session_rejects_factory_worktree_cwd_regardless_of_client() {
        // factory cwd with an allow-listed client and a full transcript.
        assert!(!is_interactive_session(
            Some("tui"),
            3,
            "/Users/ada/factory/worktrees/ocean/1712"
        ));
        // ... and with a legacy None client.
        assert!(!is_interactive_session(
            None,
            3,
            "/Users/ada/factory/worktrees/ocean/1712"
        ));
        // Only the exact `factory/worktrees` component pair matches; look-alikes
        // outside it stay interactive.
        assert!(is_interactive_session(
            Some("tui"),
            3,
            "/Users/ada/myfactory/worktrees/ocean"
        ));
        assert!(is_interactive_session(
            Some("tui"),
            3,
            "/Users/ada/factoryx/worktrees/ocean"
        ));
        assert!(is_interactive_session(
            Some("tui"),
            3,
            "/Users/ada/factory/other/ocean"
        ));
    }

    #[test]
    fn ocean_session_carries_real_user_message_count() {
        let path = Path::new("/tmp/s.json");
        let counted = json!({
            "id": "s-count",
            "workspace_root": "/tmp/project",
            "messages": [
                {"role": "user", "content": "[TUI] first real question"},
                {"role": "assistant", "content": "answer"},
                {"role": "user", "content": "<system>injected</system>"},
                {"role": "user", "content": ""},
                {"role": "user", "content": [{"type": "text", "text": "second real question"}]},
                {"role": "assistant", "content": "answer 2"}
            ]
        });
        let s = parse_ocean_session(path, &counted).expect("valid session");
        assert_eq!(s.user_messages, 2);
        assert!(is_interactive_session(
            s.client_type.as_deref(),
            s.user_messages,
            &s.cwd.to_string_lossy()
        ));

        let one = json!({
            "id": "s-one",
            "workspace_root": "/tmp/project",
            "client_type": "factory",
            "messages": [{"role": "user", "content": "only prompt"}]
        });
        let s = parse_ocean_session(path, &one).expect("valid session");
        assert_eq!(s.user_messages, 1);

        let none = json!({"id": "s-none", "workspace_root": "/tmp/project", "messages": []});
        let s = parse_ocean_session(path, &none).expect("valid session");
        assert_eq!(s.user_messages, 0);
        assert!(!is_interactive_session(
            s.client_type.as_deref(),
            s.user_messages,
            &s.cwd.to_string_lossy()
        ));
    }

    #[test]
    fn ocean_session_title_prefers_real_top_level_title_then_user_message_then_model() {
        let root = PathBuf::from("/tmp/ocean-tui-title-root");
        let path = Path::new("/tmp/s.json");

        // Real top-level title wins over the first user message after trimming and newline folding.
        let with_title = json!({
            "id": "s-real-title",
            "updated_ms": 10_000u64,
            "model": "deepseek-v4",
            "provider": "deepseek",
            "client_type": "tui",
            "workspace_root": "/tmp/ocean-tui-title-root",
            "title": "  Ship interactive\nsession filter  ",
            "messages": [{ "role": "user", "content": "[TUI] first user prompt" }]
        });
        let s = ocean_session_from_value(&root, path, &with_title).expect("valid session");
        assert_eq!(s.title, "Ship interactive session filter");
        assert_eq!(s.client_type.as_deref(), Some("tui"));

        // Long top-level title runs through trim_title clipping.
        let long_title = format!("  {}  ", "a".repeat(65));
        let with_long_title = json!({
            "id": "s-long-title",
            "updated_ms": 10_000u64,
            "workspace_root": "/tmp/ocean-tui-title-root",
            "title": long_title,
            "messages": [{ "role": "user", "content": "ignored prompt" }]
        });
        let s = ocean_session_from_value(&root, path, &with_long_title).expect("valid session");
        assert_eq!(s.title, format!("{}…", "a".repeat(59)));

        // Blank and injected-context top-level titles fall through to the first real user message.
        for rejected in [
            "",
            "   \n\t ",
            "<environment_context>details",
            "<user_instructions>details",
            "  <cwd>/repo",
            "# AGENTS.md instructions",
            "<system>details",
            "Caveat: generated output",
        ] {
            let v = json!({
                "id": "s-fallback-user",
                "updated_ms": 10_000u64,
                "model": "m",
                "provider": "p",
                "workspace_root": "/tmp/ocean-tui-title-root",
                "title": rejected,
                "messages": [{ "role": "user", "content": "[TUI] first user prompt" }]
            });
            let s = ocean_session_from_value(&root, path, &v).expect("valid session");
            assert_eq!(
                s.title, "first user prompt",
                "title {rejected:?} should fall through to first user message"
            );
        }

        // When top-level title is rejected (or absent) and no real user message exists,
        // fall through to {provider}/{model}.
        let fallback_model = json!({
            "id": "s-fallback-model",
            "updated_ms": 10_000u64,
            "model": "fake-ok",
            "provider": "fake",
            "workspace_root": "/tmp/ocean-tui-title-root",
            "title": "   ",
            "messages": [{ "role": "user", "content": "<environment_context>only noise" }]
        });
        let s = ocean_session_from_value(&root, path, &fallback_model).expect("valid session");
        assert_eq!(s.title, "fake/fake-ok");
        assert_eq!(s.client_type, None);
    }

    #[test]
    fn discover_in_filters_non_interactive_clients_and_keeps_legacy_and_tui_newest_first() {
        let base = resolver_fixture("discover-filter");
        let workspace = base.join("workspace");
        fs::create_dir_all(&workspace).expect("create workspace");

        let write_raw = |file: &str, value: serde_json::Value| {
            fs::write(
                base.join("bucket").join(file),
                serde_json::to_vec(&value).expect("encode session"),
            )
            .expect("write session");
        };

        // Legacy session without client_type (older mtime). Two real user
        // messages keep it interactive under the shared rule.
        write_raw(
            "legacy.json",
            json!({
                "id": "11111111-1111-4111-8111-111111111111",
                "updated_ms": 1_000_000u64,
                "workspace_root": workspace,
                "title": "Legacy session",
                "messages": [
                    {"role": "user", "content": "first question"},
                    {"role": "user", "content": "second question"}
                ]
            }),
        );
        // Interactive tui session (newer mtime).
        write_raw(
            "tui.json",
            json!({
                "id": "22222222-2222-4222-8222-222222222222",
                "updated_ms": 2_000_000u64,
                "client_type": "tui",
                "workspace_root": workspace,
                "title": "Interactive TUI session",
                "messages": []
            }),
        );
        // Non-interactive factory session (newest mtime — must be filtered out).
        write_raw(
            "factory.json",
            json!({
                "id": "33333333-3333-4333-8333-333333333333",
                "updated_ms": 3_000_000u64,
                "client_type": "factory",
                "workspace_root": workspace,
                "title": "Factory worker session",
                "messages": []
            }),
        );

        let mut found = Vec::new();
        discover_in(&workspace, &base, &mut found);
        sort_sessions(&mut found);

        assert_eq!(found.len(), 2, "only legacy and tui sessions should remain");
        assert_eq!(found[0].id, "22222222-2222-4222-8222-222222222222");
        assert_eq!(found[0].client_type.as_deref(), Some("tui"));
        assert_eq!(found[0].mtime, 2_000);
        assert_eq!(found[1].id, "11111111-1111-4111-8111-111111111111");
        assert_eq!(found[1].client_type, None);
        assert_eq!(found[1].mtime, 1_000);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn ocean_session_mtime_falls_back_to_file_mtime_when_updated_ms_absent() {
        let dir = fixture_dir("mtime-fallback");
        fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("session.json");
        let v = json!({
            "id": "44444444-4444-4444-8444-444444444444",
            "workspace_root": &dir,
            "title": "No updated_ms",
            "messages": []
        });
        fs::write(&path, serde_json::to_vec(&v).expect("encode session")).expect("write fixture");

        let expected_mtime = mtime_secs(&path);
        assert!(expected_mtime > 0, "fixture file should have a valid mtime");

        let s = ocean_session_from_value(&dir, &path, &v).expect("valid session");
        assert_eq!(s.mtime, expected_mtime);

        let _ = fs::remove_dir_all(&dir);
    }

    /// Mixed fixture under a virtual root so the host temp dir cannot
    /// accidentally look like `factory/worktrees`.
    fn mixed_resume_fixture(name: &str) -> (PathBuf, PathBuf) {
        let base = resolver_fixture(name);
        let root = PathBuf::from("/ocean-fixture");
        let rows: [(&str, Option<&str>, &str, &str); 9] = [
            ("1", Some("tui"), "/ocean-fixture/app", "chat tui"),
            (
                "2",
                Some("factory-console"),
                "/ocean-fixture/ops",
                "foreman a",
            ),
            (
                "3",
                Some("factory"),
                "/ocean-fixture/factory/worktrees/acme/web",
                "web run",
            ),
            (
                "4",
                Some("factory"),
                "/ocean-fixture/factory/worktrees/acme/app",
                "app run",
            ),
            ("5", Some("surface-web"), "/ocean-fixture/site", "chat web"),
            (
                "6",
                Some("factory-console"),
                "/ocean-fixture/ops",
                "foreman b",
            ),
            (
                "7",
                Some("factory"),
                "/ocean-fixture/elsewhere",
                "bare factory",
            ),
            ("8", Some("subagent"), "/ocean-fixture/app", "headless job"),
            (
                "9",
                Some("factory"),
                "/ocean-fixture/factory/worktrees/acme/app",
                "app run 2",
            ),
        ];
        for (n, client, cwd, title) in rows {
            write_client_session(
                &base,
                &format!("{n}.json"),
                &format!("20000000-0000-4000-8000-00000000000{n}"),
                Some(1_000_000 + 10_000 * n.parse::<u64>().expect("n")),
                Some(Path::new(cwd)),
                None,
                client,
                title,
            );
        }
        (base, root)
    }

    #[test]
    fn resume_picker_hides_non_interactive_and_counts_them_by_kind() {
        let (base, root) = mixed_resume_fixture("resume-hidden");
        let found = discover_for_resume_in(&root, &base, false);
        let mut titles: Vec<&str> = found.sessions.iter().map(|s| s.title.as_str()).collect();
        titles.sort_unstable();
        assert_eq!(titles, ["chat tui", "chat web"]);
        assert_eq!(
            found.hidden,
            HiddenCounts {
                foreman: 2,
                factory: 4,
                headless: 1
            }
        );
        assert_eq!(
            found.hidden.summary().as_deref(),
            Some("2 foreman threads, 4 factory runs, 1 headless run hidden")
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn hidden_counts_text_groups_thousands_and_omits_empty_kinds() {
        let counts = HiddenCounts {
            foreman: 13,
            factory: 2187,
            headless: 0,
        };
        assert_eq!(
            counts.summary().as_deref(),
            Some("13 foreman threads, 2,187 factory runs hidden")
        );
        assert_eq!(HiddenCounts::default().summary(), None);
        assert!(HiddenCounts::default().is_empty());
        assert_eq!(group_digits(1_234_567), "1,234,567");
        assert_eq!(group_digits(999), "999");
    }

    #[test]
    fn resume_show_all_groups_chats_foreman_factory_by_repo_then_headless() {
        let (base, root) = mixed_resume_fixture("resume-grouped");
        let default = discover_for_resume_in(&root, &base, false);
        let all = discover_for_resume_in(&root, &base, true);
        assert_eq!(all.sessions.len(), 9);
        assert!(all.hidden.is_empty(), "show-all hides nothing");
        assert!(default.sessions.len() < all.sessions.len());

        let grouped = group_sessions(all.sessions);
        let rows: Vec<(String, &str)> = grouped
            .iter()
            .map(|s| (session_row_tag(s), s.title.as_str()))
            .collect();
        let expected: Vec<(&str, &str)> = vec![
            ("chat", "chat web"),
            ("chat", "chat tui"),
            ("foreman", "foreman b"),
            ("foreman", "foreman a"),
            ("factory acme/app", "app run 2"),
            ("factory acme/app", "app run"),
            ("factory acme/web", "web run"),
            ("factory", "bare factory"),
            ("headless", "headless job"),
        ];
        let expected: Vec<(String, &str)> = expected
            .into_iter()
            .map(|(tag, title)| (tag.to_string(), title))
            .collect();
        assert_eq!(rows, expected);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn discover_for_resume_in_filters_and_sorts_in_root_sessions() {
        let base = resolver_fixture("resume-in-root");
        let root = base.join("workspace");
        let worktree = root.join("trees/feature");
        let other_workspace = base.join("other-workspace");
        fs::create_dir_all(&worktree).expect("create root worktree");
        fs::create_dir_all(&other_workspace).expect("create other workspace");

        let write_raw = |file: &str, value: serde_json::Value| {
            fs::write(
                base.join("bucket").join(file),
                serde_json::to_vec(&value).expect("encode session"),
            )
            .expect("write session");
        };

        let id_legacy = "10000000-0000-4000-8000-000000000001";
        let id_tui = "10000000-0000-4000-8000-000000000002";
        let id_factory = "10000000-0000-4000-8000-000000000003";
        let id_factory_console = "10000000-0000-4000-8000-000000000004";
        let id_worker = "10000000-0000-4000-8000-000000000005";
        let id_subagent = "10000000-0000-4000-8000-000000000006";
        let id_restart = "10000000-0000-4000-8000-000000000007";
        let id_other_tui = "10000000-0000-4000-8000-000000000008";
        let id_factory_worktree = "10000000-0000-4000-8000-000000000009";

        write_raw(
            "legacy.json",
            json!({
                "id": id_legacy,
                "updated_ms": 1_000_000u64,
                "workspace_root": &root,
                "title": "Legacy in-root",
                "messages": [
                    {"role": "user", "content": "first question"},
                    {"role": "user", "content": "second question"}
                ]
            }),
        );
        write_raw(
            "tui.json",
            json!({
                "id": id_tui,
                "updated_ms": 2_000_000u64,
                "client_type": "tui",
                "workspace_root": &worktree,
                "title": "TUI in-root worktree",
                "messages": []
            }),
        );
        write_raw(
            "factory.json",
            json!({
                "id": id_factory,
                "updated_ms": 3_000_000u64,
                "client_type": "factory",
                "workspace_root": &root,
                "title": "Factory session",
                "messages": []
            }),
        );
        write_raw(
            "factory-console.json",
            json!({
                "id": id_factory_console,
                "updated_ms": 4_000_000u64,
                "client_type": "factory-console",
                "workspace_root": &root,
                "title": "Factory console session",
                "messages": []
            }),
        );
        write_raw(
            "worker.json",
            json!({
                "id": id_worker,
                "updated_ms": 5_000_000u64,
                "client_type": "agentsworld/worker",
                "workspace_root": &root,
                "title": "Worker session",
                "messages": []
            }),
        );
        write_raw(
            "subagent.json",
            json!({
                "id": id_subagent,
                "updated_ms": 6_000_000u64,
                "client_type": "ocean-subagent",
                "workspace_root": &root,
                "title": "Subagent session",
                "messages": []
            }),
        );
        write_raw(
            "restart.json",
            json!({
                "id": id_restart,
                "updated_ms": 7_000_000u64,
                "client_type": "ocean-daemon-restart",
                "workspace_root": &root,
                "title": "Restart session",
                "messages": []
            }),
        );
        write_raw(
            "factory-worktree.json",
            json!({
                "id": id_factory_worktree,
                "updated_ms": 8_500_000u64,
                "client_type": "tui",
                "cwd": "/Users/ada/factory/worktrees/ocean/1712",
                "workspace_root": &other_workspace,
                "title": "Agent worktree tui session",
                "messages": [
                    {"role": "user", "content": "first"},
                    {"role": "user", "content": "second"}
                ]
            }),
        );
        write_raw(
            "bad-id.json",
            json!({
                "id": "not-a-uuid",
                "updated_ms": 8_000_000u64,
                "client_type": "tui",
                "workspace_root": &root,
                "title": "Bad id session",
                "messages": []
            }),
        );
        write_raw(
            "other-tui.json",
            json!({
                "id": id_other_tui,
                "updated_ms": 9_000_000u64,
                "client_type": "tui",
                "workspace_root": &other_workspace,
                "title": "Other workspace TUI",
                "messages": []
            }),
        );

        let interactive = discover_for_resume_in(&root, &base, false);
        assert!(!interactive.fell_back_global);
        let interactive_ids: Vec<&str> =
            interactive.sessions.iter().map(|s| s.id.as_str()).collect();
        // The factory-worktree tui session (2 real user messages) is headless
        // by cwd, so only the tui and legacy in-root sessions remain.
        assert_eq!(interactive_ids, vec![id_tui, id_legacy]);
        assert_eq!(interactive.sessions[0].worktree, "trees/feature");
        assert_eq!(interactive.sessions[1].worktree, "main");

        // `include_all` bypasses the interactive filter but not the cwd rule:
        // the factory-worktree session stays headless and out of this list.
        let all = discover_for_resume_in(&root, &base, true);
        assert!(!all.fell_back_global);
        let all_ids: Vec<&str> = all.sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            all_ids,
            vec![
                id_restart,
                id_subagent,
                id_worker,
                id_factory_console,
                id_factory,
                id_tui,
                id_legacy,
            ]
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn discover_for_resume_in_falls_back_to_other_workspaces_when_root_has_no_matches() {
        let base = resolver_fixture("resume-fallback");
        let factory_only_root = base.join("factory-only");
        let empty_root = base.join("empty-root");
        let other_a = base.join("other-a");
        let other_b = base.join("other-b");
        for dir in [&factory_only_root, &empty_root, &other_a, &other_b] {
            fs::create_dir_all(dir).expect("create workspace fixture");
        }

        let write_raw = |file: &str, value: serde_json::Value| {
            fs::write(
                base.join("bucket").join(file),
                serde_json::to_vec(&value).expect("encode session"),
            )
            .expect("write session");
        };

        let id_root_factory = "20000000-0000-4000-8000-000000000001";
        let id_other_older = "20000000-0000-4000-8000-000000000002";
        let id_other_newer = "20000000-0000-4000-8000-000000000003";
        let id_other_factory = "20000000-0000-4000-8000-000000000004";

        write_raw(
            "root-factory.json",
            json!({
                "id": id_root_factory,
                "updated_ms": 5_000_000u64,
                "client_type": "factory",
                "workspace_root": &factory_only_root,
                "title": "Only factory in root",
                "messages": []
            }),
        );
        write_raw(
            "other-older.json",
            json!({
                "id": id_other_older,
                "updated_ms": 2_000_000u64,
                "client_type": "tui",
                "workspace_root": &other_a,
                "title": "Older other TUI",
                "messages": []
            }),
        );
        write_raw(
            "other-newer.json",
            json!({
                "id": id_other_newer,
                "updated_ms": 6_000_000u64,
                "client_type": "tui",
                "workspace_root": &other_b,
                "title": "Newer other TUI",
                "messages": []
            }),
        );
        write_raw(
            "other-factory.json",
            json!({
                "id": id_other_factory,
                "updated_ms": 7_000_000u64,
                "client_type": "factory",
                "workspace_root": &other_b,
                "title": "Other factory session",
                "messages": []
            }),
        );
        write_raw(
            "other-bad-id.json",
            json!({
                "id": "not-a-uuid",
                "updated_ms": 8_000_000u64,
                "client_type": "tui",
                "workspace_root": &other_b,
                "title": "Other bad id",
                "messages": []
            }),
        );

        let from_factory_only = discover_for_resume_in(&factory_only_root, &base, false);
        assert!(from_factory_only.fell_back_global);
        let factory_only_ids: Vec<&str> = from_factory_only
            .sessions
            .iter()
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(factory_only_ids, vec![id_other_newer, id_other_older]);
        assert_eq!(
            from_factory_only.sessions[0].client_type.as_deref(),
            Some("tui")
        );

        let from_empty = discover_for_resume_in(&empty_root, &base, false);
        assert!(from_empty.fell_back_global);
        let empty_ids: Vec<&str> = from_empty.sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(empty_ids, vec![id_other_newer, id_other_older]);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn short_cwd_abbreviates_under_injected_home_and_keeps_non_matching_paths() {
        let home = Path::new("/Users/ada");

        assert_eq!(short_cwd(Path::new("/Users/ada"), Some(home)), "~");
        assert_eq!(
            short_cwd(Path::new("/Users/ada/src/ocean"), Some(home)),
            "~/src/ocean"
        );
        // Sharing only leading characters must not abbreviate.
        assert_eq!(
            short_cwd(Path::new("/Users/ada2/src"), Some(home)),
            "/Users/ada2/src"
        );
        // Missing or empty home returns cwd verbatim.
        assert_eq!(
            short_cwd(Path::new("/Users/ada/src/ocean"), None),
            "/Users/ada/src/ocean"
        );
        assert_eq!(
            short_cwd(Path::new("/Users/ada/src/ocean"), Some(Path::new(""))),
            "/Users/ada/src/ocean"
        );
    }

    #[test]
    fn matches_resume_query_filters_by_title_cwd_or_id_prefix() {
        let session = Session {
            id: "AbCd1234-5678-90ef-aaaa-bbbbbbbbbbbb".to_string(),
            title: "Fix Resume Picker Filtering".to_string(),
            cwd: PathBuf::from("/Users/ada/Src/Ocean-OS"),
            worktree: "main".to_string(),
            branch: Some("feat/resume".to_string()),
            client_type: Some("tui".to_string()),
            user_messages: 2,
            mtime: 1_700_000_000,
            path: PathBuf::from("/tmp/session.json"),
        };

        // Empty and whitespace queries match every session.
        assert!(matches_resume_query(&session, ""));
        assert!(matches_resume_query(&session, "   \t\n  "));

        // Case-insensitive title substring.
        assert!(matches_resume_query(&session, "resume picker"));
        assert!(matches_resume_query(&session, "FILTERING"));

        // Case-insensitive cwd substring.
        assert!(matches_resume_query(&session, "src/ocean-os"));
        assert!(matches_resume_query(&session, "ADA"));

        // Case-insensitive id prefix.
        assert!(matches_resume_query(&session, "abcd12"));
        assert!(matches_resume_query(&session, "ABCD"));

        // Mid-id substring that is not a prefix must not match.
        assert!(!matches_resume_query(&session, "1234-5678"));
        assert!(!matches_resume_query(&session, "90ef"));

        // Unrelated miss.
        assert!(!matches_resume_query(&session, "nonexistent-term"));
    }

    fn grouping_session(client_type: Option<&str>, user_messages: usize, cwd: &str) -> Session {
        Session {
            id: "11111111-2222-3333-4444-555555555555".to_string(),
            title: "grouping".to_string(),
            cwd: PathBuf::from(cwd),
            worktree: "main".to_string(),
            branch: None,
            client_type: client_type.map(str::to_string),
            user_messages,
            mtime: 1_700_000_000,
            path: PathBuf::from("/tmp/session.json"),
        }
    }

    #[test]
    fn session_grouping_maps_client_type_messages_and_cwd_to_kind_and_tag() {
        let factory_cwd = "/x/factory/worktrees/acme/app";
        let cases: [(
            &str,
            Option<&str>,
            usize,
            &str,
            SessionKind,
            Option<&str>,
            String,
        ); 9] = [
            (
                "interactive tui session",
                Some("tui"),
                0,
                "/tmp/project",
                SessionKind::Chat,
                None,
                SessionKind::Chat.as_str().to_string(),
            ),
            (
                "factory client under a factory worktree",
                Some("factory"),
                0,
                factory_cwd,
                SessionKind::Factory,
                Some("acme/app"),
                format!("{} acme/app", SessionKind::Factory.as_str()),
            ),
            (
                "factory client with an unrelated cwd",
                Some("factory"),
                3,
                "/tmp/project",
                SessionKind::Factory,
                None,
                SessionKind::Factory.as_str().to_string(),
            ),
            (
                "legacy record with fewer than 2 user messages",
                None,
                1,
                "/tmp/project",
                SessionKind::Headless,
                None,
                SessionKind::Headless.as_str().to_string(),
            ),
            (
                "legacy record with 2 user messages",
                None,
                2,
                "/tmp/project",
                SessionKind::Chat,
                None,
                SessionKind::Chat.as_str().to_string(),
            ),
            (
                "factory-console client",
                Some("factory-console"),
                0,
                "/tmp/project",
                SessionKind::Foreman,
                None,
                SessionKind::Foreman.as_str().to_string(),
            ),
            (
                "factory-console client under a factory worktree",
                Some("factory-console"),
                5,
                factory_cwd,
                SessionKind::Foreman,
                None,
                SessionKind::Foreman.as_str().to_string(),
            ),
            (
                "tui client under a factory worktree",
                Some("tui"),
                5,
                factory_cwd,
                SessionKind::Factory,
                Some("acme/app"),
                format!("{} acme/app", SessionKind::Factory.as_str()),
            ),
            (
                "unknown client",
                Some("agentsworld/worker"),
                5,
                "/tmp/project",
                SessionKind::Headless,
                None,
                SessionKind::Headless.as_str().to_string(),
            ),
        ];
        for (name, client_type, user_messages, cwd, kind, sub_group, tag) in cases {
            let session = grouping_session(client_type, user_messages, cwd);
            let grouping = session_grouping(&session);
            assert_eq!(grouping.kind, kind, "{name}: kind");
            assert_eq!(
                grouping.sub_group.as_deref(),
                sub_group,
                "{name}: sub_group"
            );
            assert_eq!(session_row_tag(&session), tag, "{name}: tag");
        }
    }

    #[test]
    fn session_grouping_tags_use_the_picker_kind_strings() {
        assert_eq!(
            session_row_tag(&grouping_session(Some("tui"), 0, "/tmp/project")),
            "chat"
        );
        assert_eq!(
            session_row_tag(&grouping_session(
                Some("factory-console"),
                0,
                "/tmp/project"
            )),
            "foreman"
        );
        assert_eq!(
            session_row_tag(&grouping_session(
                Some("factory"),
                0,
                "/x/factory/worktrees/acme/app"
            )),
            "factory acme/app"
        );
        assert_eq!(
            session_row_tag(&grouping_session(Some("factory"), 0, "/tmp/project")),
            "factory"
        );
        assert_eq!(
            session_row_tag(&grouping_session(None, 1, "/tmp/project")),
            "headless"
        );
    }

    /// Live check against the real session store. Ignored by default (machine-
    /// specific); run with `cargo test -- --ignored --nocapture live_discovery`.
    #[test]
    #[ignore]
    fn live_discovery_dump() {
        let root = std::env::var("OCEAN_TUI_LIST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/Users/risingtidesdev/dev/ocean-os"));
        let found = discover(&root);
        println!(
            "discovered {} ocean sessions under {}",
            found.len(),
            root.display()
        );
        for s in found.iter().take(15) {
            println!("  [{}] {} · {}", s.worktree, ago(s.mtime), s.title);
        }
    }
}

#[cfg(test)]
mod live_transcript {
    use super::*;
    #[test]
    #[ignore]
    fn dump_one_transcript() {
        // Newest ocean-os session on disk.
        let root = PathBuf::from("/Users/risingtidesdev/dev/ocean-os");
        let sessions = discover(&root);
        let Some(s) = sessions.first() else {
            println!("no sessions");
            return;
        };
        let hist = load_transcript(&s.path);
        println!("session '{}' → {} messages", s.title, hist.len());
        for m in hist.iter().take(6) {
            let preview: String = m.text.chars().take(70).collect();
            println!("  {}: {}", m.role, preview);
        }
    }
}
