//! What the daemon needs to know about every session at once: the summaries it
//! lists, the display text it searches, and the turns a restart has to settle.
//!
//! The session files stay the only authority. Saving and resuming a session
//! never look here, and a read of the index first walks the store and reads again
//! only the files that changed. An index that is missing, damaged or written by
//! another version is therefore built again from the files.

use super::{
    count_real_user_messages, metadata_if_present, read_session, read_session_file, search,
    session_display_title, sessions_dir, transcript_entry, Session,
};
use crate::{turn_hooks, HistorySearchHit};
use anyhow::{anyhow, Context};
use ocean_core::{RequestId, SessionId, SessionSummary};
use ocean_hooks::payload::Outcome;
use rusqlite::{
    ffi, params, types::Type, Connection, OptionalExtension as _, Row, Transaction,
    TransactionBehavior,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    cmp::Reverse,
    collections::HashMap,
    ffi::OsStr,
    fs::Metadata,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const INDEX_FILE: &str = "session-index.db";

/// Raise this when a column changes, or a rule that fills one: display titles,
/// user-message counting, transcript text, the restart flags, bad endings.
const VERSION: i64 = 6;

/// `sessions` holds one copy per session, ranked as the resume loader ranks
/// them. A file that holds no session keeps a row without a summary, so it is
/// not parsed again until it changes.
const SCHEMA: &str = "
CREATE TABLE folders (
    name  TEXT PRIMARY KEY,
    stamp INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE files (
    id                INTEGER PRIMARY KEY,
    session           BLOB NOT NULL,
    folder            TEXT NOT NULL,
    stamp             INTEGER,
    bytes             INTEGER NOT NULL,
    updated_ms        INTEGER,
    messages          INTEGER,
    unfinished        INTEGER,
    owes_continuation INTEGER,
    bad_ending        TEXT,
    summary           TEXT,
    UNIQUE (session, folder)
);
CREATE TABLE entries (
    id           INTEGER PRIMARY KEY,
    file         INTEGER NOT NULL REFERENCES files (id) ON DELETE CASCADE,
    message      INTEGER NOT NULL,
    role         TEXT NOT NULL,
    timestamp_ms INTEGER,
    text         TEXT NOT NULL
);
CREATE INDEX entries_by_file ON entries (file);
CREATE VIEW sessions AS
SELECT * FROM files AS file
WHERE summary IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM files AS other
    WHERE other.session = file.session
      AND other.summary IS NOT NULL
      AND (other.updated_ms, other.messages, other.folder)
        > (file.updated_ms, file.messages, file.folder)
);
";

/// A last turn that ended without doing what it was asked, and that nobody
/// stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BadEnding {
    pub turn: RequestId,
    pub outcome: Outcome,
    /// What `last_turn_error` of the session says.
    pub error: Option<String>,
    pub ended_ms: i64,
    /// Ocean had started the turn by itself.
    #[serde(default)]
    pub wake: bool,
}

/// What a list of the running turns needs to know about their sessions, and
/// about those where nothing runs any more.
#[derive(Debug, Default)]
pub struct SessionOverview {
    pub sessions: HashMap<SessionId, SessionSummary>,
    pub bad_endings: Vec<(SessionSummary, BadEnding)>,
}

/// Some filesystems move file times in steps of up to two seconds. A time that
/// close to now may hide a second change made in the same step, so it is not
/// recorded and the next pass looks again.
const CLOCK_STEP: Duration = Duration::from_secs(2);

/// The derived index of one session store. See the module docs.
#[derive(Debug)]
pub(crate) struct SessionIndex {
    store: PathBuf,
    file: PathBuf,
    connection: Mutex<Option<Connection>>,
}

impl SessionIndex {
    pub(crate) fn new(config_dir: &Path) -> Self {
        Self {
            store: sessions_dir(config_dir),
            file: config_dir.join(INDEX_FILE),
            connection: Mutex::new(None),
        }
    }

    /// Every session, optionally only those of one workspace root. A project's
    /// sessions stay together, newest first; sessions without a root come last.
    ///
    /// The page that goes on `after` a session comes from the index as the page
    /// before it left it, without a walk over the store.
    pub(crate) fn list(
        &self,
        workspace_root: Option<&str>,
        after: Option<SessionId>,
    ) -> anyhow::Result<Vec<SessionSummary>> {
        let summaries = |index: &Connection| {
            let mut statement = index.prepare_cached("SELECT summary FROM sessions")?;
            let summaries = statement.query_map([], |row| decoded(row, 0))?;
            summaries.collect::<rusqlite::Result<Vec<SessionSummary>>>()
        };
        let continued = after.and_then(|after| {
            let sessions = summaries(self.index().as_ref()?).ok()?;
            let held = sessions.iter().any(|session| session.id == after);
            held.then_some(sessions)
        });
        let mut sessions = match continued {
            Some(sessions) => sessions,
            None => self.read(|index, _| Ok(summaries(index)?))?,
        };
        if let Some(root) = workspace_root {
            sessions.retain(|session| session.workspace_root.as_deref() == Some(root));
        }
        sessions.sort_by_cached_key(|session| {
            (
                session.workspace_root.is_none(),
                session.workspace_root.clone(),
                Reverse((session.updated_ms, session.id)),
            )
        });
        Ok(sessions)
    }

    /// The sessions with these ids, and every one whose last turn ended badly.
    pub(crate) fn overview(&self, ids: &[SessionId]) -> anyhow::Result<SessionOverview> {
        self.read(|index, _| {
            let mut one =
                index.prepare_cached("SELECT summary FROM sessions WHERE session = ?1")?;
            let mut sessions = HashMap::new();
            for id in ids {
                let summary = one.query_row([id], |row| decoded(row, 0)).optional()?;
                sessions.extend(summary.map(|summary| (*id, summary)));
            }
            let bad_endings = index
                .prepare_cached(
                    "SELECT summary, bad_ending FROM sessions WHERE bad_ending IS NOT NULL",
                )?
                .query_map([], |row| Ok((decoded(row, 0)?, decoded(row, 1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(SessionOverview {
                sessions,
                bad_endings,
            })
        })
    }

    /// The best `limit` transcript entries for `query`.
    pub(crate) fn search(
        &self,
        query: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<HistorySearchHit>> {
        self.read(|index, _| Ok(search::search(index, query, limit)?))
    }

    /// Sessions whose last turn was still running when its daemon stopped, and
    /// what kept any session file from being read.
    pub(crate) fn unfinished(&self) -> anyhow::Result<(Vec<Session>, Vec<anyhow::Error>)> {
        self.load("unfinished", is_unfinished)
    }

    /// Sessions that still owe their user a restart continuation, and what kept
    /// any session file from being read.
    pub(crate) fn owing_continuation(&self) -> anyhow::Result<(Vec<Session>, Vec<anyhow::Error>)> {
        self.load("owes_continuation", owes_continuation)
    }

    /// Load the sessions `column` marks from their files. `holds` is the rule
    /// behind the column.
    fn load(
        &self,
        column: &str,
        holds: fn(&Session) -> bool,
    ) -> anyhow::Result<(Vec<Session>, Vec<anyhow::Error>)> {
        self.read(|index, mut problems| {
            let copies = |filter: &str| -> rusqlite::Result<Vec<PathBuf>> {
                let mut statement =
                    index.prepare(&format!("SELECT folder, session FROM {filter}"))?;
                let copies = statement.query_map([], |row| {
                    let (folder, id) = (row.get::<_, String>(0)?, row.get::<_, SessionId>(1)?);
                    Ok(self.store.join(folder).join(format!("{id}.json")))
                })?;
                copies.collect()
            };
            for path in copies("files WHERE summary IS NULL")? {
                problems.push(anyhow!("{} does not hold a session", path.display()));
            }
            let mut sessions = Vec::new();
            for path in copies(&format!("sessions WHERE {column}"))? {
                match read_session(&path) {
                    Ok(session) if holds(&session) => sessions.push(session),
                    Ok(_) => {}
                    Err(error) => problems.push(error),
                }
            }
            Ok((sessions, problems))
        })
    }

    fn index(&self) -> MutexGuard<'_, Option<Connection>> {
        self.connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Bring the index up to date with the store, then read from it. The reader
    /// also gets what kept any folder or file from being indexed.
    ///
    /// A fault in the index itself is answered by building it again: on disk
    /// first, and in memory when the disk will not take it.
    fn read<T: Default>(
        &self,
        read: impl Fn(&Connection, Vec<anyhow::Error>) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let mut current = self.index();
        let store_exists = self
            .store
            .try_exists()
            .with_context(|| format!("read {}", self.store.display()))?;
        if !store_exists {
            *current = None;
            remove_index(&self.file);
            return Ok(T::default());
        }
        let opened = current.take().map_or_else(|| open(Some(&self.file)), Ok);
        let mut attempt = |index: rusqlite::Result<Connection>| -> anyhow::Result<T> {
            let mut index = index?;
            let problems = refresh(&mut index, &self.store)?;
            let value = read(&index, problems)?;
            *current = Some(index);
            Ok(value)
        };
        attempt(opened)
            .or_else(|error| {
                index_fault(error, "building the session index again")?;
                remove_index(&self.file);
                attempt(open(Some(&self.file)))
            })
            .or_else(|error| {
                index_fault(error, "keeping the session index in memory")?;
                attempt(open(None))
            })
    }
}

/// Pass on an error that is about the store; report one that is about the index.
fn index_fault(error: anyhow::Error, answer: &str) -> anyhow::Result<()> {
    if !error.is::<rusqlite::Error>() {
        return Err(error);
    }
    tracing::warn!(%error, "session index cannot be used; {answer}");
    Ok(())
}

fn open(file: Option<&Path>) -> rusqlite::Result<Connection> {
    let mut index = match file {
        Some(file) => {
            create_private(file);
            Connection::open(file)?
        }
        None => Connection::open_in_memory()?,
    };
    index.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
    index.pragma_update(None, "synchronous", "NORMAL")?;
    index.pragma_update(None, "foreign_keys", true)?;
    // Text leaves the index with the session file it came from.
    index.pragma_update(None, "secure_delete", true)?;
    match index.pragma_query_value(None, "user_version", |row| row.get(0))? {
        VERSION => {}
        0 => {
            let creation = index.transaction_with_behavior(TransactionBehavior::Immediate)?;
            creation.execute_batch(SCHEMA)?;
            creation.pragma_update(None, "user_version", VERSION)?;
            creation.commit()?;
        }
        other => {
            return Err(rusqlite::Error::SqliteFailure(
                ffi::Error::new(ffi::SQLITE_SCHEMA),
                Some(format!("it has version {other}, not {VERSION}")),
            ))
        }
    }
    Ok(index)
}

/// Create the index readable by its owner only, because it repeats what sessions
/// say. SQLite gives its side files the same mode. If this fails, opening the
/// index says why.
fn create_private(file: &Path) {
    let mut options = std::fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let _ = options.open(file);
}

fn remove_index(file: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let mut path = file.as_os_str().to_owned();
        path.push(suffix);
        let _ = std::fs::remove_file(path);
    }
}

/// What the index already knows about one session file.
struct Known {
    stamp: Option<i64>,
    bytes: i64,
}

/// One pass over the store.
struct Pass<'c> {
    index: Transaction<'c>,
    started: SystemTime,
    problems: Vec<anyhow::Error>,
}

/// Make the index match the store and return what could not be read.
///
/// A folder is listed again only when its modification time moved, and a file
/// is parsed again only when its time or size did. A save replaces the session
/// file, which moves both.
fn refresh(index: &mut Connection, store: &Path) -> anyhow::Result<Vec<anyhow::Error>> {
    let mut pass = Pass {
        index: index.transaction_with_behavior(TransactionBehavior::Immediate)?,
        started: SystemTime::now(),
        problems: Vec::new(),
    };
    let mut folders = pass.known_folders()?;
    let mut files = pass.known_files()?;
    let mut loose = Vec::new();
    let entries = std::fs::read_dir(store).with_context(|| format!("read {}", store.display()))?;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                pass.problems.push(error.into());
                continue;
            }
        };
        let path = entry.path();
        match metadata_if_present(&path) {
            Ok(Some(metadata)) if metadata.is_dir() => {
                let name = entry.file_name().to_string_lossy().into_owned();
                let recorded = folders.remove(&name);
                let known = files.remove(&name).unwrap_or_default();
                pass.folder(&name, &path, &metadata, recorded, known)?;
            }
            // A session file from before workspace folders.
            Ok(Some(_)) => loose.extend(session_of(&entry.file_name())),
            Ok(None) => {}
            Err(error) => pass.problem(&path, error),
        }
    }
    pass.files("", store, loose, files.remove("").unwrap_or_default())?;
    for (folder, known) in files {
        for id in known.into_keys() {
            pass.forget(&folder, id)?;
        }
    }
    for folder in folders.into_keys() {
        pass.record_folder(&folder, None)?;
    }
    pass.index.commit()?;
    Ok(pass.problems)
}

impl Pass<'_> {
    fn known_folders(&self) -> rusqlite::Result<HashMap<String, i64>> {
        self.index
            .prepare_cached("SELECT name, stamp FROM folders")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect()
    }

    fn known_files(&self) -> rusqlite::Result<HashMap<String, HashMap<SessionId, Known>>> {
        let mut files = HashMap::<_, HashMap<_, _>>::new();
        let mut statement = self
            .index
            .prepare_cached("SELECT folder, session, stamp, bytes FROM files")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let known = Known {
                stamp: row.get(2)?,
                bytes: row.get(3)?,
            };
            files
                .entry(row.get(0)?)
                .or_default()
                .insert(row.get(1)?, known);
        }
        Ok(files)
    }

    fn problem(&mut self, path: &Path, error: std::io::Error) {
        self.problems
            .push(anyhow!("reading {}: {error}", path.display()));
    }

    fn folder(
        &mut self,
        name: &str,
        path: &Path,
        metadata: &Metadata,
        recorded: Option<i64>,
        known: HashMap<SessionId, Known>,
    ) -> anyhow::Result<()> {
        let unchanged = recorded.is_some() && recorded == stamp(metadata);
        let listed = if unchanged {
            known.keys().copied().collect()
        } else {
            let listed = std::fs::read_dir(path).and_then(|entries| {
                entries
                    .map(|entry| Ok(session_of(&entry?.file_name())))
                    .collect::<std::io::Result<Vec<_>>>()
            });
            match listed {
                Ok(listed) => listed.into_iter().flatten().collect(),
                Err(error) => {
                    self.problem(path, error);
                    self.record_folder(name, None)?;
                    return self.files(name, path, Vec::new(), known).map(drop);
                }
            }
        };
        // A folder counts as seen only once everything in it is indexed.
        let complete = self.files(name, path, listed, known)?;
        let seen = complete.then(|| self.settled(metadata)).flatten();
        if !(unchanged && complete) && (recorded.is_some() || seen.is_some()) {
            self.record_folder(name, seen)?;
        }
        Ok(())
    }

    /// Index the listed session files of one folder and forget the others it is
    /// known to have held. False when a listed file has to be looked at again.
    fn files(
        &mut self,
        folder: &str,
        path: &Path,
        listed: Vec<SessionId>,
        mut known: HashMap<SessionId, Known>,
    ) -> anyhow::Result<bool> {
        let mut complete = true;
        for id in listed {
            let path = path.join(format!("{id}.json"));
            match self.file(folder, &path, id, known.get(&id)) {
                Ok(true) => drop(known.remove(&id)),
                Ok(false) => complete = false,
                Err(error) => return Err(error),
            }
        }
        for id in known.into_keys() {
            self.forget(folder, id)?;
        }
        Ok(complete)
    }

    /// Index one session file. False when there is no regular file to read.
    fn file(
        &mut self,
        folder: &str,
        path: &Path,
        id: SessionId,
        known: Option<&Known>,
    ) -> anyhow::Result<bool> {
        let metadata = match metadata_if_present(path) {
            Ok(Some(metadata)) if metadata.is_file() => metadata,
            Ok(_) => return Ok(false),
            Err(error) => {
                self.problem(path, error);
                return Ok(false);
            }
        };
        let bytes = i64::try_from(metadata.len())?;
        if known.is_some_and(|known| {
            known.stamp.is_some() && known.stamp == stamp(&metadata) && known.bytes == bytes
        }) {
            return Ok(true);
        }
        let session = match read_session_file(path) {
            Ok(text) => serde_json::from_str::<Session>(&text)
                .ok()
                .filter(|session| session.id == id),
            Err(error) if error.kind() == ErrorKind::InvalidData => None,
            Err(error) => {
                self.problem(path, error);
                return Ok(false);
            }
        };
        self.forget(folder, id)?;
        self.insert(folder, id, self.settled(&metadata), bytes, session)?;
        Ok(true)
    }

    fn insert(
        &self,
        folder: &str,
        id: SessionId,
        stamp: Option<i64>,
        bytes: i64,
        session: Option<Session>,
    ) -> anyhow::Result<()> {
        let summary = session
            .as_ref()
            .map(|session| serde_json::to_string(&summarize(session)))
            .transpose()?;
        let bad_ending = session
            .as_ref()
            .and_then(bad_ending)
            .map(|ending| serde_json::to_string(&ending))
            .transpose()?;
        self.index
            .prepare_cached(
                "INSERT INTO files (session, folder, stamp, bytes, updated_ms, messages,
                                    unfinished, owes_continuation, bad_ending, summary)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )?
            .execute(params![
                id,
                folder,
                stamp,
                bytes,
                session.as_ref().map(|session| session.updated_ms),
                session.as_ref().map(|session| session.messages.len()),
                session.as_ref().map(is_unfinished),
                session.as_ref().map(owes_continuation),
                bad_ending,
                summary,
            ])?;
        let file = self.index.last_insert_rowid();
        let mut insert = self.index.prepare_cached(
            "INSERT INTO entries (file, message, role, timestamp_ms, text)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        for (message, stored) in session.iter().flat_map(|s| s.messages.iter().enumerate()) {
            let entry = transcript_entry(stored);
            let text = search::single_spaced(&entry.text);
            if matches!(entry.role.as_str(), "user" | "assistant") && !text.is_empty() {
                insert.execute(params![file, message, entry.role, entry.timestamp_ms, text])?;
            }
        }
        Ok(())
    }

    fn forget(&self, folder: &str, id: SessionId) -> rusqlite::Result<()> {
        self.index
            .prepare_cached("DELETE FROM files WHERE session = ?1 AND folder = ?2")?
            .execute(params![id, folder])
            .map(drop)
    }

    fn record_folder(&self, name: &str, stamp: Option<i64>) -> rusqlite::Result<()> {
        match stamp {
            Some(stamp) => self
                .index
                .prepare_cached("INSERT OR REPLACE INTO folders (name, stamp) VALUES (?1, ?2)")?
                .execute(params![name, stamp]),
            None => self
                .index
                .prepare_cached("DELETE FROM folders WHERE name = ?1")?
                .execute([name]),
        }
        .map(drop)
    }

    /// The time to record for a file or folder, unless a change still to come
    /// could carry it too. See [`CLOCK_STEP`].
    fn settled(&self, metadata: &Metadata) -> Option<i64> {
        let distance = match self.started.duration_since(metadata.modified().ok()?) {
            Ok(age) => age,
            Err(ahead) => ahead.duration(),
        };
        (distance >= CLOCK_STEP).then(|| stamp(metadata)).flatten()
    }
}

fn stamp(metadata: &Metadata) -> Option<i64> {
    let modified = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(modified.as_nanos()).ok()
}

/// The session a file belongs to. The resume loader looks for exactly this name,
/// so a file with any other one can never be opened.
fn session_of(name: &OsStr) -> Option<SessionId> {
    let id = name.to_str()?.strip_suffix(".json")?;
    let parsed = SessionId::parse_str(id).ok()?;
    (parsed.to_string() == id).then_some(parsed)
}

fn is_unfinished(session: &Session) -> bool {
    session.last_turn_status.as_deref() == Some("running")
        && session
            .durable_turn
            .as_ref()
            .is_some_and(|turn| turn.finished_ms.is_none())
}

fn owes_continuation(session: &Session) -> bool {
    session.pending_continuation.is_some()
}

fn bad_ending(session: &Session) -> Option<BadEnding> {
    let outcome = turn_hooks::outcome(session)?;
    if matches!(outcome, Outcome::Completed | Outcome::Cancelled) {
        return None;
    }
    let turn = session.durable_turn.as_ref()?;
    Some(BadEnding {
        turn: turn.request_id,
        outcome,
        error: session.last_turn_error.clone(),
        ended_ms: turn.finished_ms?,
        wake: turn.is_wake(),
    })
}

fn summarize(session: &Session) -> SessionSummary {
    SessionSummary {
        id: session.id,
        model: session.model.clone(),
        turns: session.messages.len() as u32,
        title: session_display_title(session),
        workspace_root: session.workspace_root.clone(),
        git_branch: session.git_branch.clone(),
        updated_ms: Some(session.updated_ms),
        client_type: session.client_type.clone(),
        cwd: session.cwd.clone(),
        user_messages: Some(count_real_user_messages(&session.messages)),
    }
}

/// Decode a stored value. One that does not decode is a fault in the index.
pub(super) fn decoded<T: DeserializeOwned>(row: &Row<'_>, column: usize) -> rusqlite::Result<T> {
    serde_json::from_str(row.get_ref(column)?.as_str()?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(column, Type::Text, Box::new(error))
    })
}

#[cfg(test)]
mod tests {
    use super::super::{read_observer, save};
    use super::*;
    use ocean_agent_sdk::turn_notes;
    use ocean_core::CONTINUATION_MARKER;
    use ocean_protocol::{Content, Message, ToolResultMessage};
    use serde_json::json;
    use std::fs::File;

    /// A session store in a temporary config folder.
    struct Store(tempfile::TempDir);

    impl Store {
        fn new() -> Self {
            Self(tempfile::tempdir().unwrap())
        }

        fn index(&self) -> SessionIndex {
            SessionIndex::new(self.0.path())
        }

        fn sessions(&self) -> PathBuf {
            sessions_dir(self.0.path())
        }

        fn save(&self, root: &str, text: &str) -> (Session, PathBuf) {
            let mut session =
                Session::new_with_route(SessionId::new_v4(), "fake-ok".into(), "fake".into());
            session.workspace_root = Some(root.into());
            session.replace_messages(vec![Message::user_text(text)]);
            let path = save(self.0.path(), &session).unwrap();
            (session, path)
        }

        fn reads(&self) -> usize {
            read_observer::under(&self.sessions()).values().sum()
        }

        /// Leave the store alone for an hour, so its file times are settled.
        fn settle(&self) {
            let hour_ago = SystemTime::now() - Duration::from_secs(3600);
            let settle = |path: &Path| File::open(path).unwrap().set_modified(hour_ago).unwrap();
            for folder in std::fs::read_dir(self.sessions()).unwrap() {
                let folder = folder.unwrap().path();
                if folder.is_dir() {
                    for file in std::fs::read_dir(&folder).unwrap() {
                        settle(&file.unwrap().path());
                    }
                }
                settle(&folder);
            }
        }
    }

    fn titles(index: &SessionIndex) -> Vec<String> {
        titles_of(index.list(None, None).unwrap())
    }

    fn titles_of(sessions: Vec<SessionSummary>) -> Vec<String> {
        sessions.into_iter().map(|session| session.title).collect()
    }

    fn found(index: &SessionIndex, query: &str) -> Vec<String> {
        let hits = index.search(query, 20).unwrap();
        hits.into_iter().map(|hit| hit.excerpt).collect()
    }

    #[test]
    fn a_session_file_is_read_again_only_after_it_changed() {
        let store = Store::new();
        let (mut first, _) = store.save("/w/a", "first question");
        store.save("/w/b", "second question");
        store.save("/w/b", "third question");
        store.settle();

        let index = store.index();
        assert_eq!(titles(&index).len(), 3);
        assert_eq!(found(&index, "question").len(), 3);
        assert_eq!(store.reads(), 3);

        drop(index);
        let index = store.index();
        assert_eq!(titles(&index).len(), 3);
        assert_eq!(store.reads(), 3, "a restart starts from the kept index");

        first.replace_messages(vec![Message::user_text("changed question")]);
        save(store.0.path(), &first).unwrap();
        store.settle();
        assert_eq!(found(&index, "changed question"), ["changed question"]);
        assert!(titles(&index).contains(&"changed question".to_owned()));
        assert!(found(&index, "first question").is_empty());
        assert_eq!(store.reads(), 6, "every time moved with the clock");
        titles(&index);
        assert_eq!(store.reads(), 6);
    }

    /// A second change can carry the time of the first one. While that is still
    /// possible, neither the file nor its folder is taken as seen.
    #[test]
    fn a_change_that_moves_no_file_time_is_still_seen() {
        let store = Store::new();
        let (session, path) = store.save("/w/a", "before");
        let folder = path.parent().unwrap().to_owned();
        let index = store.index();
        assert_eq!(titles(&index), ["before"]);

        let times = [&path, &folder].map(|path| path.metadata().unwrap().modified().unwrap());
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, text.replace("before", "behind")).unwrap();
        let mut other = session.clone();
        other.id = SessionId::new_v4();
        let other_path = folder.join(format!("{}.json", other.id));
        std::fs::write(other_path, serde_json::to_vec(&other).unwrap()).unwrap();
        for (path, time) in [&path, &folder].into_iter().zip(times) {
            File::open(path).unwrap().set_modified(time).unwrap();
        }

        let mut titles = titles(&index);
        titles.sort();
        assert_eq!(titles, ["before", "behind"]);
    }

    /// Otherwise a client that reads a long list page by page has the whole
    /// store looked through once for each of them.
    #[test]
    fn a_later_page_continues_the_list_of_the_first_one() {
        let store = Store::new();
        let (first, _) = store.save("/w/a", "first");
        let index = store.index();
        let after = |session: &Session| titles_of(index.list(None, Some(session.id)).unwrap());
        assert_eq!(after(&first), ["first"], "there is no list yet");

        let (second, _) = store.save("/w/b", "second");
        assert_eq!(after(&first), ["first"]);
        assert_eq!(titles(&index), ["first", "second"]);
        assert_eq!(after(&first), ["first", "second"]);

        // A session the list does not hold begins a new one.
        let (third, _) = store.save("/w/c", "third");
        assert_eq!(after(&second), ["first", "second"]);
        assert_eq!(after(&third), ["first", "second", "third"]);

        // An index that does not answer is built again.
        let damage = "UPDATE files SET summary = '{}'";
        index
            .index()
            .as_ref()
            .unwrap()
            .execute_batch(damage)
            .unwrap();
        assert_eq!(after(&first), ["first", "second", "third"]);
    }

    #[test]
    fn a_missing_damaged_or_foreign_index_is_built_again() {
        type Damage = fn(&Path);
        let damage: [(&str, Damage); 5] = [
            ("removed", |file| std::fs::remove_file(file).unwrap()),
            ("overwritten", |file| {
                std::fs::write(file, "no database ".repeat(1000)).unwrap()
            }),
            ("another version", |file| {
                let index = Connection::open(file).unwrap();
                index
                    .pragma_update(None, "user_version", VERSION + 1)
                    .unwrap();
            }),
            ("undecodable", |file| {
                let index = Connection::open(file).unwrap();
                index
                    .execute_batch("UPDATE files SET summary = '{}'")
                    .unwrap();
            }),
            ("no place on disk", |file| {
                std::fs::remove_file(file).unwrap();
                std::fs::create_dir(file).unwrap();
            }),
        ];
        for (name, damage) in damage {
            let store = Store::new();
            store.save("/w/a", "keep this answer");
            store.settle();
            assert_eq!(titles(&store.index()), ["keep this answer"]);
            damage(&store.0.path().join(INDEX_FILE));

            let index = store.index();
            assert_eq!(titles(&index), ["keep this answer"], "{name}");
            assert_eq!(found(&index, "this answer"), ["keep this answer"], "{name}");
            assert_eq!(store.reads(), 2, "{name}: rebuilt once");
        }
    }

    #[test]
    fn one_session_with_several_files_shows_its_newest_copy() {
        let store = Store::new();
        let (mut session, newest) = store.save("/w/a", "middle copy");
        session.updated_ms += 1;
        session.messages = vec![Message::user_text("newest copy")];
        std::fs::write(&newest, serde_json::to_vec(&session).unwrap()).unwrap();
        let name = newest.file_name().unwrap();
        let mut older = |folder: PathBuf, text: &str| {
            session.updated_ms -= 1;
            session.messages = vec![Message::user_text(text)];
            std::fs::create_dir_all(&folder).unwrap();
            let path = folder.join(name);
            std::fs::write(&path, serde_json::to_vec(&session).unwrap()).unwrap();
            path
        };
        let bucket = older(store.sessions().join("other"), "older copy");
        let loose = older(store.sessions(), "oldest copy");

        let index = store.index();
        assert_eq!(titles(&index), ["newest copy"]);
        assert_eq!(found(&index, "copy"), ["newest copy"]);
        assert!(bucket.exists() && loose.exists(), "listing deletes nothing");

        std::fs::remove_file(&newest).unwrap();
        assert_eq!(titles(&index), ["older copy"]);
        std::fs::remove_dir_all(bucket.parent().unwrap()).unwrap();
        assert_eq!(titles(&index), ["oldest copy"]);
        assert_eq!(found(&index, "copy"), ["oldest copy"]);
    }

    #[test]
    fn deleted_sessions_leave_the_index() {
        let store = Store::new();
        let (_, first) = store.save("/w/a", "first secret");
        let (_, second) = store.save("/w/b", "second secret");
        store.save("/w/c", "third secret");
        store.settle();
        let index = store.index();
        assert_eq!(found(&index, "secret").len(), 3);

        std::fs::remove_file(first).unwrap();
        std::fs::remove_dir_all(second.parent().unwrap()).unwrap();
        assert_eq!(titles(&index), ["third secret"]);
        assert_eq!(found(&index, "secret"), ["third secret"]);

        std::fs::remove_dir_all(store.sessions()).unwrap();
        assert!(titles(&index).is_empty());
        assert!(!store.0.path().join(INDEX_FILE).exists());
    }

    #[test]
    fn a_file_that_holds_no_session_is_reported_and_parsed_once() {
        let store = Store::new();
        let (session, path) = store.save("/w/a", "good");
        let good = std::fs::read(&path).unwrap();
        for bad in [&b"{ not json"[..], b"\xff\xfe", b"{\"id\":\"x\"}"] {
            std::fs::write(&path, bad).unwrap();
            store.settle();
            let reads = store.reads();
            let index = store.index();
            assert!(titles(&index).is_empty());
            for _ in 0..2 {
                let (sessions, problems) = index.unfinished().unwrap();
                assert!(sessions.is_empty());
                assert_eq!(problems.len(), 1);
                assert!(problems[0].to_string().contains(&session.id.to_string()));
            }
            assert_eq!(store.reads(), reads + 1);
            // A different size, so the next round's file is seen as a new one.
            std::fs::write(&path, &good).unwrap();
            store.settle();
            assert_eq!(titles(&index), ["good"]);
        }
    }

    /// Search used to refuse a store above 64 MiB, whatever filled it.
    #[test]
    fn search_works_however_large_the_session_files_are() {
        let store = Store::new();
        let (mut session, _) = store.save("/w/a", "where did the lighthouse go");
        session
            .messages
            .push(Message::ToolResult(ToolResultMessage {
                tool_call_id: "call".into(),
                tool_name: "bash".into(),
                content: vec![Content::text("x".repeat(65 * 1024 * 1024))],
                is_error: false,
                timestamp: 1,
            }));
        let path = save(store.0.path(), &session).unwrap();
        assert!(path.metadata().unwrap().len() > 64 * 1024 * 1024);

        let index = store.index();
        assert_eq!(found(&index, "lighthouse"), ["where did the lighthouse go"]);
        let kept = store.0.path().join(INDEX_FILE).metadata().unwrap().len();
        assert!(kept < 1024 * 1024, "tool output is not kept: {kept} bytes");
    }

    /// What the index keeps of a session. A change here has to come with a new
    /// [`VERSION`], or existing installs go on showing the old rows.
    #[test]
    fn the_kept_columns_belong_to_this_version() {
        let store = Store::new();
        let id = "2f1c0f7a-0000-4000-8000-000000000001";
        let folder = store.sessions().join("-w-a");
        std::fs::create_dir_all(&folder).unwrap();
        let text = |text: &str| json!([{"type": "text", "text": text}]);
        let notes = turn_notes::hook_context(&["what a hook said".into()])
            + &turn_notes::looked_up_code("1\tfn a() {}");
        let session = json!({
            "id": id, "created_ms": 1, "updated_ms": 2, "model": "m", "provider": "p",
            "workspace_root": "/w/a", "cwd": "/w/a/b", "git_branch": "main", "client_type": "tui",
            "last_turn_status": "running",
            "durable_turn": {
                "request_id": id, "started_ms": 1, "prompt": "Fix", "accepted_user_boundary": 1
            },
            "messages": [
                {"role": "user", "timestamp": 3, "content": text(&format!(
                    "[TUI] {notes}[workspace: cwd /w/a/b | root /w/a | branch main]\n\
                     Fix  the\nparser"
                ))},
                {"role": "user", "timestamp": 4, "content": text("<environment_context>x")},
                {"role": "toolResult", "tool_call_id": "c", "tool_name": "bash", "timestamp": 5,
                 "is_error": false, "content": text("tool output")},
                Message::runtime_note("3 more rounds."),
                {"role": "user", "timestamp": 6,
                 "content": text(&format!("[TUI] {CONTINUATION_MARKER}"))},
                {"role": "user", "timestamp": 7,
                 "content": text(&format!("[TUI] {}", ocean_core::wake::MARKER))},
            ]
        });
        std::fs::write(
            folder.join(format!("{id}.json")),
            serde_json::to_vec(&session).unwrap(),
        )
        .unwrap();
        let index = store.index();
        assert_eq!(
            serde_json::to_value(index.list(None, None).unwrap()).unwrap(),
            json!([{
                "id": id, "model": "m", "turns": 6, "title": "Fix the parser",
                "workspace_root": "/w/a", "git_branch": "main", "updated_ms": 2,
                "client_type": "tui", "cwd": "/w/a/b", "user_messages": 1
            }])
        );
        assert_eq!(index.unfinished().unwrap().0.len(), 1);
        assert_eq!(index.owing_continuation().unwrap().0.len(), 0);
        let index = index.index();
        let entries = index
            .as_ref()
            .unwrap()
            .prepare("SELECT message, role, timestamp_ms, text FROM entries ORDER BY id")
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<(u32, String, i64, String)>>>()
            .unwrap();
        assert_eq!(
            entries,
            [
                (0, "user".into(), 3, "Fix the parser".into()),
                (1, "user".into(), 4, "<environment_context>x".into()),
                (4, "user".into(), 6, CONTINUATION_MARKER.into()),
                (5, "user".into(), 7, ocean_core::wake::MARKER.into()),
            ]
        );
        assert_eq!(VERSION, 6);
    }

    #[test]
    fn the_last_turn_of_a_session_says_whether_it_ended_badly() {
        let store = Store::new();
        let index = store.index();
        let (mut session, _) = store.save("/w/a", "Paint the stripes");
        let mut turn: ocean_core::DurableSessionTurn = serde_json::from_value(json!({
            "request_id": session.id, "started_ms": 1, "prompt": "Paint the stripes"
        }))
        .unwrap();
        turn.finished_ms = Some(7);
        session.durable_turn = Some(turn);
        let mut ending = |status: &str, error: Option<&str>| {
            session.last_turn_status = Some(status.into());
            session.last_turn_error = error.map(str::to_owned);
            save(store.0.path(), &session).unwrap();
            let overview = index.overview(&[]).unwrap();
            assert!(overview.sessions.is_empty(), "nobody asked for one");
            overview.bad_endings.into_iter().next()
        };
        for status in ["interrupted", "max_turns", "repeat", "failed"] {
            let (summary, ending) = ending(status, Some("why")).unwrap();
            assert_eq!(summary.title, "Paint the stripes");
            assert_eq!(ending.outcome.as_str(), status);
            assert_eq!(ending.error.as_deref(), Some("why"));
            assert_eq!((ending.turn, ending.ended_ms), (summary.id, 7));
        }
        assert!(ending("completed", None).is_none());
        assert!(ending("failed", Some("cancelled")).is_none());
        assert!(ending("running", None).is_none());

        let ids = [session.id, SessionId::new_v4()];
        let sessions = index.overview(&ids).unwrap().sessions;
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[&session.id].title, "Paint the stripes");
    }

    /// The words of the first message are saved with its turn, before the
    /// message itself.
    #[test]
    fn a_first_turn_that_just_began_names_its_session() {
        let store = Store::new();
        let (mut session, _) = store.save("/w/a", "");
        session.messages.clear();
        assert_eq!(session_display_title(&session), "");
        session.durable_turn = serde_json::from_value(json!({
            "request_id": session.id, "started_ms": 1, "prompt": "Paint  the\nstripes"
        }))
        .unwrap();
        assert_eq!(session_display_title(&session), "Paint the stripes");
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_can_read_the_index() {
        use std::os::unix::fs::PermissionsExt;

        let store = Store::new();
        store.save("/w/a", "private");
        let index = store.index();
        titles(&index);
        for suffix in ["", "-wal", "-shm"] {
            let file = store.0.path().join(format!("{INDEX_FILE}{suffix}"));
            let mode = file.metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{}", file.display());
        }
    }
}
