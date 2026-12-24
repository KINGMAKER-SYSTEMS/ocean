//! `GET /v1/host-sessions`: the Claude Code, Codex and Pi sessions kept on the
//! computer this daemon runs on, for a client that lists them next to Ocean's.
//!
//! Read-only, from the session files those programs write under `HOME`. A
//! session's folder is the one it was last moved to, else the first `cwd`, both
//! as recorded in its file, because the names of the folders around the file
//! cannot be turned back into a path. Codex compresses the sessions it has not
//! touched for about a week; those are not listed.
//!
//! A title holds a person's own words. It goes into the answer and nowhere
//! else: no log line, no error and no Observatory row, and no type here that
//! holds one implements `Debug`. The answer goes only to a caller on this
//! computer (`host_guard::asked_on_this_computer`, with the limit it names),
//! which is also the only place where the resume command works.

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    extract::Request,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::host_guard;

/// How many sessions one answer lists, counted after filtering.
const MAX_SESSIONS: usize = 500;
/// A session whose file changed this recently counts as active.
const ACTIVE_WINDOW: Duration = Duration::from_secs(90);
/// How far into a session file its folder and first words are looked for.
const HEAD_BYTES: u64 = 1024 * 1024;
/// How much of each end of a session file is searched for the session's name and
/// the folder it was moved to. Claude Code writes both again and again.
const END_BYTES: u64 = 64 * 1024;
/// The longest line that is read whole. A pasted picture is part of its line.
const LINE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_TITLE_CHARS: usize = 70;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
enum Program {
    Claude,
    Codex,
    Pi,
}

/// Where each program keeps its sessions under `HOME`, and how many folders
/// down the files are: one per project, or year, month and day for Codex.
const STORES: [(Program, &str, usize); 3] = [
    (Program::Claude, ".claude/projects", 1),
    (Program::Codex, ".codex/sessions", 3),
    (Program::Pi, ".pi/agent/sessions", 1),
];

#[derive(Serialize)]
struct HostSession {
    program: Program,
    id: String,
    /// The last name the user gave the session, else the program's own name for
    /// it, else the first words typed into it. `None` when it has none of them.
    title: Option<String>,
    folder: String,
    updated_ms: u64,
    active: bool,
    /// Opens the session again when run in `folder`. Needs no quoting.
    resume: String,
}

struct SessionFile {
    program: Program,
    path: PathBuf,
    size: u64,
    changed: SystemTime,
}

/// What a session file says about its session.
#[derive(Clone)]
struct Facts {
    id: String,
    folder: String,
    title: Option<String>,
}

/// What a file said when it had this size and time. `facts` is `None` for a file
/// that does not belong in the list.
struct SeenFile {
    size: u64,
    changed: SystemTime,
    facts: Option<Facts>,
}

type SeenFiles = HashMap<PathBuf, SeenFile>;

pub(super) async fn list(request: Request) -> Response {
    static SEEN: LazyLock<Arc<Mutex<SeenFiles>>> = LazyLock::new(Arc::default);

    if !host_guard::asked_on_this_computer(&request) {
        return refusal(StatusCode::FORBIDDEN, "not_this_computer");
    }
    // One scan at a time: the next one finds what this one read.
    let mut seen = Arc::clone(&SEEN).lock_owned().await;
    let scan = tokio::task::spawn_blocking(move || match std::env::home_dir() {
        Some(home) => sessions(&home, SystemTime::now(), &mut seen),
        None => Vec::new(),
    });
    match scan.await {
        Ok(sessions) => Json(json!({ "ok": true, "sessions": sessions })).into_response(),
        Err(_) => refusal(StatusCode::INTERNAL_SERVER_ERROR, "host_sessions_failed"),
    }
}

fn refusal(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({ "ok": false, "code": code }))).into_response()
}

/// The sessions kept under `home`, the last changed one first. `seen` holds the
/// files read by the previous call and afterwards those this call needed.
fn sessions(home: &Path, now: SystemTime, seen: &mut SeenFiles) -> Vec<HostSession> {
    let mut files = Vec::new();
    for (program, store, depth) in STORES {
        collect_files(program, &home.join(store), depth, &mut files);
    }
    files.sort_unstable_by_key(|file| Reverse(file.changed));

    let codex_names = codex_names(home);
    let mut known = std::mem::take(seen);
    let mut listed = Vec::new();
    let mut ids = HashSet::new();
    for file in files {
        if listed.len() == MAX_SESSIONS {
            break;
        }
        let facts = match known.remove(&file.path) {
            Some(known) if known.size == file.size && known.changed == file.changed => known.facts,
            _ => read_facts(&file),
        };
        if let Some(mut facts) = facts.clone() {
            if file.program == Program::Codex {
                facts.title = codex_names.get(&facts.id).cloned().or(facts.title);
            }
            // An older copy of a session opens the same one again.
            if ids.insert((file.program, facts.id.clone())) {
                listed.push(host_session(&file, facts, now));
            }
        }
        seen.insert(
            file.path,
            SeenFile {
                size: file.size,
                changed: file.changed,
                facts,
            },
        );
    }
    listed
}

fn host_session(file: &SessionFile, facts: Facts, now: SystemTime) -> HostSession {
    let open_again = match file.program {
        Program::Claude => "claude --resume",
        Program::Codex => "codex resume",
        Program::Pi => "pi --session",
    };
    HostSession {
        program: file.program,
        resume: format!("{open_again} {}", facts.id),
        id: facts.id,
        title: facts.title,
        folder: facts.folder,
        updated_ms: file
            .changed
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_millis() as u64),
        // A time ahead of the clock is a change that just happened.
        active: now
            .duration_since(file.changed)
            .map_or(true, |age| age <= ACTIVE_WINDOW),
    }
}

/// Collect the session files exactly `depth` folders below `dir`.
fn collect_files(program: Program, dir: &Path, depth: usize, files: &mut Vec<SessionFile>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        if depth > 0 {
            collect_files(program, &path, depth - 1, files);
        } else if path
            .extension()
            .is_some_and(|extension| extension == "jsonl")
        {
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            if let (true, Ok(changed)) = (meta.is_file(), meta.modified()) {
                files.push(SessionFile {
                    program,
                    path,
                    size: meta.len(),
                    changed,
                });
            }
        }
    }
}

/// Read what a file says about its session. `None` when no person can go on
/// with it: a helper that another session started, a run without a person, a
/// session of AgentsWorld, or a file without a folder or a usable id.
fn read_facts(file: &SessionFile) -> Option<Facts> {
    let mut lines = BufReader::new(File::open(&file.path).ok()?);
    // Claude Code knows a session by its file name, the others by a recorded id.
    let mut id = match file.program {
        Program::Claude => file.path.file_stem()?.to_str().map(str::to_owned),
        Program::Codex | Program::Pi => None,
    };
    let mut folder = None;
    let mut moved_to = None;
    let mut words = None;
    // The last name from each source, in the order in which they count.
    let mut names = [None, None, None];
    let mut read = 0;
    while read < END_BYTES || (read < HEAD_BYTES && (folder.is_none() || words.is_none())) {
        let Some((length, entry)) = next_entry(&mut lines, LINE_BYTES) else {
            break;
        };
        read += length;
        let (facts, message) = match file.program {
            Program::Codex => (&entry["payload"], &entry["payload"]),
            Program::Claude | Program::Pi => (&entry, &entry["message"]),
        };
        if let (None, Some(cwd)) = (&folder, facts["cwd"].as_str()) {
            if is_unattended(facts) {
                return None;
            }
            folder = Some(cwd.to_owned());
            id = id.or_else(|| facts["id"].as_str().map(str::to_owned));
        }
        if words.is_none() {
            words = typed_words(&entry, message);
        }
        note_change(&entry, &mut names, &mut moved_to);
    }
    // The other end of the file. A line cut at its start is not JSON.
    let tail = read.max(file.size.saturating_sub(END_BYTES));
    lines.seek(SeekFrom::Start(tail)).ok()?;
    let mut lines = lines.take(END_BYTES);
    while let Some((_, entry)) = next_entry(&mut lines, END_BYTES) {
        note_change(&entry, &mut names, &mut moved_to);
    }
    Some(Facts {
        id: id.filter(|id| is_plain_id(id))?,
        folder: moved_to
            .or(folder)
            .filter(|folder| !is_agentsworld_folder(folder))?,
        title: names.into_iter().flatten().next().or(words),
    })
}

/// The next line, at most `longest` bytes of it, and how long it was. A line
/// that is not JSON is `Null`.
fn next_entry(lines: impl BufRead, longest: u64) -> Option<(u64, Value)> {
    let mut line = Vec::new();
    let length = lines.take(longest).read_until(b'\n', &mut line).ok()?;
    let entry = serde_json::from_slice(&line).unwrap_or_default();
    (length > 0).then_some((length as u64, entry))
}

/// Whether the entry that names the folder belongs to a helper of another
/// session or to a one-off run (`claude -p`).
fn is_unattended(facts: &Value) -> bool {
    facts["isSidechain"] == true
        || facts["entrypoint"] == "sdk-cli"
        || facts["thread_source"] == "subagent"
        || !facts["source"]["subagent"].is_null()
}

/// AgentsWorld's checkouts and its scratch folder. The rule for Ocean's own
/// chats, `ocean_core::is_interactive_session`, knows only the checkouts.
fn is_agentsworld_folder(folder: &str) -> bool {
    let names: Vec<_> = Path::new(folder).iter().collect();
    names
        .windows(2)
        .any(|pair| pair[0] == "factory" && (pair[1] == "worktrees" || pair[1] == "scratch"))
}

/// Whether an id can stand in a shell command as it is, and not as an option.
fn is_plain_id(id: &str) -> bool {
    id.starts_with(|first: char| first.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|each| each.is_ascii_alphanumeric() || each == '-' || each == '_')
}

/// Keep what an entry that Claude Code or Pi writes about its session changes:
/// the name (the user's own first, then the program's, then its summary) or the
/// folder.
fn note_change(entry: &Value, names: &mut [Option<String>; 3], moved_to: &mut Option<String>) {
    let (source, name) = match entry["type"].as_str() {
        Some("custom-title") => (0, &entry["customTitle"]),
        Some("session_info") => (0, &entry["name"]),
        Some("ai-title") => (1, &entry["aiTitle"]),
        Some("summary") => (2, &entry["summary"]),
        Some("relocated") => {
            if let Some(folder) = entry["relocatedCwd"].as_str() {
                *moved_to = Some(folder.to_owned());
            }
            return;
        }
        _ => return,
    };
    if let Some(name) = name.as_str().and_then(tidy_title) {
        names[source] = Some(name);
    }
}

/// The first words a person typed in this message, if it is a person's.
fn typed_words(entry: &Value, message: &Value) -> Option<String> {
    if message["role"] != "user" || entry["isMeta"] == true {
        return None;
    }
    match &message["content"] {
        Value::String(text) => tidy_title(without_injected_text(text)),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block["text"].as_str())
            .find_map(|text| tidy_title(without_injected_text(text))),
        _ => None,
    }
}

/// Drop what a program put in front of the typed text: whole `<tag>` elements,
/// and Codex's copy of the project's instructions.
fn without_injected_text(text: &str) -> &str {
    let mut rest = text.trim_start();
    if rest.starts_with("# AGENTS.md instructions") {
        return "";
    }
    while let Some(after) = after_leading_element(rest) {
        rest = after.trim_start();
    }
    rest
}

/// The text behind the `<tag ...>...</tag>` element that `text` starts with.
fn after_leading_element(text: &str) -> Option<&str> {
    let tag = text
        .strip_prefix('<')?
        .split(|each: char| !(each.is_ascii_alphanumeric() || "-_:".contains(each)))
        .next()
        .filter(|tag| !tag.is_empty())?;
    let (_, after) = text.split_once(&format!("</{tag}>"))?;
    Some(after)
}

/// One line without control characters, cut to a length a list can show.
fn tidy_title(text: &str) -> Option<String> {
    let line = text
        .split(|each: char| each.is_whitespace() || each.is_control())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    match line.char_indices().nth(MAX_TITLE_CHARS) {
        Some((end, _)) => Some(format!("{}…", &line[..end])),
        None => Some(line).filter(|line| !line.is_empty()),
    }
}

/// The names Codex keeps for its sessions, by session id. It adds a line for
/// every new name, so the last one counts.
fn codex_names(home: &Path) -> HashMap<String, String> {
    let index = fs::read(home.join(".codex/session_index.jsonl")).unwrap_or_default();
    index
        .split(|&byte| byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .filter_map(|entry| {
            let name = tidy_title(entry["thread_name"].as_str()?)?;
            Some((entry["id"].as_str()?.to_owned(), name))
        })
        .collect()
}

#[cfg(test)]
mod tests;
