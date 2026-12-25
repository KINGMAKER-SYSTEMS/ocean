//! The definitions of a repository, stored by the Git id of the file's content.
//!
//! All worktrees and commits of a repository share the rows, and a row is never
//! out of date: another content has another id. What a worktree changed on disk is
//! read for each [`Files`] and stays in memory.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use ocean_ast::Lang;
use ocean_core::private_files::is_private_path;
use rusqlite::{params, Connection, ErrorCode, TransactionBehavior};
use sha2::{Digest, Sha256};

use crate::git::{git, texts};

/// Raise this when a column changes or `ocean_ast::definitions` finds something
/// else. An index of another version is built again.
const VERSION: i64 = 1;

const SCHEMA: &str = "
DROP TABLE IF EXISTS definitions;
DROP TABLE IF EXISTS blobs;
CREATE TABLE blobs (
    id       INTEGER PRIMARY KEY,
    hash     TEXT NOT NULL,
    language TEXT NOT NULL,
    used     INTEGER NOT NULL,
    UNIQUE (hash, language)
);
CREATE TABLE definitions (
    blob      INTEGER NOT NULL REFERENCES blobs (id) ON DELETE CASCADE,
    name      TEXT NOT NULL,
    parents   TEXT NOT NULL,
    kind      TEXT NOT NULL,
    depth     INTEGER NOT NULL,
    first     INTEGER NOT NULL,
    last      INTEGER NOT NULL,
    signature TEXT,
    is_test   INTEGER NOT NULL
);
CREATE INDEX definitions_by_name ON definitions (name);
CREATE INDEX definitions_by_blob ON definitions (blob);
";

/// Of a larger file only the path is known.
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// How much source is read and parsed between two saves.
const BATCH_BYTES: u64 = 8 * 1024 * 1024;
/// How many days a file's content, and a whole index, stay without being used.
const KEPT_DAYS: i64 = 30;
const KEPT: Duration = Duration::from_secs(KEPT_DAYS as u64 * 24 * 60 * 60);
/// How long to wait while another process saves.
const BUSY_LIMIT: Duration = Duration::from_secs(5);

/// Held while this process parses what is new. Many chats can start at once in the
/// worktrees of one repository, and one of them does the work for all.
static LEARNING: Mutex<()> = Mutex::new(());

/// One definition, as the pack needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) name: String,
    /// The names of what it stands in directly, separated by spaces.
    pub(crate) parents: String,
    pub(crate) kind: String,
    pub(crate) depth: usize,
    pub(crate) lines: RangeInclusive<usize>,
    /// `None` when the file has errors: its lines may then be wrong, and only the
    /// name is to be shown.
    pub(crate) signature: Option<String>,
    pub(crate) is_test: bool,
}

impl Entry {
    /// Whether it only holds other definitions.
    pub(crate) fn is_container(&self) -> bool {
        matches!(self.kind.as_str(), "impl" | "mod" | "namespace")
    }
}

/// The files that Git tracks in a worktree or a commit, without links, submodules
/// and files that may hold credentials.
#[derive(Debug, Default)]
pub struct Files {
    /// The whole id of the commit, when this is not a worktree.
    pub(crate) commit: Option<String>,
    /// The content of each path.
    blobs: BTreeMap<String, String>,
    /// What differs on disk from `blobs`.
    changed: HashMap<String, Changed>,
    /// For each content that can be indexed, the first path in each language.
    holders: HashMap<String, Vec<(Lang, String)>>,
    /// The paths by their last part.
    by_name: HashMap<String, Vec<String>>,
}

#[derive(Debug, Default)]
struct Changed {
    text: String,
    entries: Vec<Entry>,
}

impl Files {
    fn new(commit: Option<String>, listed: impl Iterator<Item = (String, String)>) -> Self {
        // A path with a line break could write lines of its own into a pack.
        let blobs = listed.filter(|(path, _)| {
            !is_private_path(Path::new(path)) && !path.contains(char::is_control)
        });
        Self {
            commit,
            blobs: blobs.collect(),
            ..Self::default()
        }
    }

    fn arrange(mut self) -> Self {
        for (path, hash) in &self.blobs {
            let name = path.rsplit('/').next().unwrap_or(path);
            self.by_name
                .entry(name.to_string())
                .or_default()
                .push(path.clone());
            if let Some(lang) = language(path).filter(|_| !self.changed.contains_key(path)) {
                let holders = self.holders.entry(hash.clone()).or_default();
                if holders.iter().all(|(other, _)| *other != lang) {
                    holders.push((lang, path.clone()));
                }
            }
        }
        self
    }

    pub fn contains(&self, path: &str) -> bool {
        self.blobs.contains_key(path)
    }

    /// The one file that a text means with `path`: by its whole path, by the end of
    /// it, or by an absolute path or an address that ends with it.
    pub(crate) fn find(&self, path: &str) -> Option<&str> {
        let path = path.strip_prefix("./").unwrap_or(path);
        if let Some((known, _)) = self.blobs.get_key_value(path) {
            return Some(known);
        }
        let candidates = self.by_name.get(path.rsplit('/').next()?)?;
        if path.starts_with(['/', '~']) || path.contains("://") {
            let ends = path.match_indices('/').map(|(at, _)| &path[at + 1..]);
            let whole = |end: &str| candidates.iter().find(|known| *known == end);
            return ends.filter_map(whole).next().map(String::as_str);
        }
        let ends = |known: &&String| {
            known
                .strip_suffix(path)
                .is_some_and(|rest| rest.ends_with('/'))
        };
        let mut matching = candidates.iter().filter(ends);
        let found = matching.next()?;
        matching.next().is_none().then_some(found)
    }
}

pub struct Index {
    file: PathBuf,
    db: Connection,
    /// The top folder of the worktree.
    pub(crate) root: PathBuf,
    /// The folder below it that the index was opened for, such as `web/src/`.
    below: String,
}

impl Index {
    /// The index of the repository that has a worktree at `repository`, in a file in
    /// `folder`. Other indexes there that nobody used for a month are removed.
    pub fn open(folder: &Path, repository: &Path) -> Result<Self> {
        let question = [
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--show-toplevel",
            "--show-prefix",
        ];
        let answer = String::from_utf8(git(repository, &question, String::new())?)?;
        let mut answers = answer.lines();
        let (shared, root) = answers.next().zip(answers.next()).context("no worktree")?;
        let shared = Path::new(shared).canonicalize()?;
        let hash = Sha256::digest(shared.as_os_str().as_encoded_bytes());
        std::fs::create_dir_all(folder)?;
        let file = folder.join(format!("{hash:x}.db"));
        remove_unused(folder, KEPT, Some(&file));
        Ok(Self {
            db: open(&file)?,
            file,
            root: Path::new(root).canonicalize()?,
            below: answers.next().unwrap_or_default().to_string(),
        })
    }

    /// The files of the worktree as they are now, with their definitions indexed.
    pub fn worktree(&mut self) -> Result<Files> {
        let root = &self.root;
        let (listed, changed) = std::thread::scope(|scope| {
            let listed = scope.spawn(|| git(root, &["ls-files", "-s", "-z"], String::new()));
            // `diff-files` is faster, but also names files whose time alone is new: all
            // files of a copied checkout, which would then be parsed for every chat.
            let changed = git(root, &["ls-files", "-m", "-z"], String::new());
            // One that needs a filter whose program is missing here ends the whole list.
            let changed = changed.or_else(|_| {
                let names = ["diff-files", "--name-only", "-z"];
                git(root, &names, String::new())
            });
            (listed.join().expect("listing does not panic"), changed)
        });
        let mut files = Files::new(None, records(&listed?));
        for path in texts(&changed?) {
            if !files.contains(path) {
                continue;
            }
            match read_changed(&self.root, path) {
                Some(changed) => {
                    files.changed.insert(path.to_string(), changed);
                }
                None => {
                    files.blobs.remove(path);
                }
            }
        }
        self.learn(files.arrange())
    }

    /// The files of a commit, with their definitions indexed. `None` when the
    /// repository does not have it.
    pub fn commit(&mut self, commit: &str) -> Result<Option<Files>> {
        let is_id = commit.len() >= 4 && commit.bytes().all(|byte| byte.is_ascii_hexdigit());
        let name = format!("{commit}^{{commit}}");
        let whole = ["rev-parse", "--verify", "--quiet", &name];
        let Some(whole) = is_id.then(|| self.git(&whole).ok()).flatten() else {
            return Ok(None);
        };
        let commit = String::from_utf8(whole)?.trim().to_string();
        let listed = self.git(&["ls-tree", "-r", "-z", "--full-tree", &commit])?;
        let files = Files::new(Some(commit), records(&listed));
        self.learn(files.arrange()).map(Some)
    }

    /// `path` as somebody names it who works in the folder that the index was
    /// opened for.
    pub(crate) fn shown_path(&self, path: &str) -> String {
        match path.strip_prefix(&self.below) {
            Some(rest) => rest.to_string(),
            None => "../".repeat(self.below.matches('/').count()) + path,
        }
    }

    fn git(&self, args: &[&str]) -> Result<Vec<u8>> {
        git(&self.root, args, String::new())
    }

    /// Indexes what is new in `files`. A damaged index is built again once.
    fn learn(&mut self, files: Files) -> Result<Files> {
        if let Err(error) = self.add_new(&files) {
            if !self.remove_damaged(&error) {
                return Err(error);
            }
            self.db = open(&self.file)?;
            self.add_new(&files)?;
        }
        Ok(files)
    }

    /// Removes the index if `error` says that it is damaged, and returns whether it
    /// did. The next one to open it builds it again.
    pub(crate) fn remove_damaged(&self, error: &anyhow::Error) -> bool {
        let is_damaged = error.downcast_ref().is_some_and(is_damaged);
        if is_damaged {
            remove(&self.file);
        }
        is_damaged
    }

    fn add_new(&mut self, files: &Files) -> Result<()> {
        let today = today();
        if self.missing(files, today)?.is_empty() {
            return Ok(());
        }
        let _one = LEARNING.lock().unwrap_or_else(PoisonError::into_inner);
        // The one before may have added them.
        let new = self.missing(files, today)?;
        let sizes = self.sizes(&new)?;
        let mut batch = Vec::new();
        let mut bytes = 0;
        for ((hash, lang), size) in new.into_iter().zip(sizes) {
            match size {
                // A partial clone may lack it.
                None => continue,
                Some(size) if size > MAX_FILE_BYTES => {
                    self.save(&[(hash, lang, Vec::new())], today)?;
                }
                Some(size) => {
                    batch.push((hash, lang));
                    bytes += size;
                }
            }
            if bytes > BATCH_BYTES {
                self.index(&std::mem::take(&mut batch), today)?;
                bytes = 0;
            }
        }
        self.index(&batch, today)
    }

    /// The contents in `files` that are not in the index. The others are marked as
    /// used.
    fn missing<'f>(&mut self, files: &'f Files, today: i64) -> Result<Vec<(&'f str, Lang)>> {
        let mut known = HashSet::new();
        let mut unused = Vec::new();
        {
            // A question for each content would take longer than a turn waits.
            let question = "SELECT id, hash, language, used FROM blobs";
            let mut statement = self.db.prepare_cached(question)?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let holders = files.holders.get_key_value(row.get_ref(1)?.as_str()?);
                let Some((hash, held)) = holders else {
                    continue;
                };
                let language = row.get_ref(2)?.as_str()?;
                let Some((lang, _)) = held.iter().find(|(lang, _)| lang.name() == language) else {
                    continue;
                };
                known.insert((hash.as_str(), *lang));
                if row.get::<_, i64>(3)? < today {
                    unused.push(row.get(0)?);
                }
            }
        }
        if !unused.is_empty() {
            self.mark_used(&unused, today)?;
        }
        let holders = files.holders.iter();
        let mut new: Vec<_> = holders
            .flat_map(|(hash, held)| held.iter().map(move |(lang, _)| (hash.as_str(), *lang)))
            .filter(|content| !known.contains(content))
            .collect();
        new.sort_by_key(|(hash, _)| *hash);
        Ok(new)
    }

    fn mark_used(&mut self, ids: &[i64], today: i64) -> Result<()> {
        let change = self.change()?;
        for id in ids {
            change
                .prepare_cached("UPDATE blobs SET used = ? WHERE id = ?")?
                .execute([today, *id])?;
        }
        change.execute("DELETE FROM blobs WHERE used < ?", [today - KEPT_DAYS])?;
        Ok(change.commit()?)
    }

    fn change(&mut self) -> rusqlite::Result<rusqlite::Transaction<'_>> {
        self.db
            .transaction_with_behavior(TransactionBehavior::Immediate)
    }

    fn sizes(&self, blobs: &[(&str, Lang)]) -> Result<Vec<Option<u64>>> {
        if blobs.is_empty() {
            return Ok(Vec::new());
        }
        let hashes = blobs.iter().map(|(hash, _)| format!("{hash}\n")).collect();
        let output = git(&self.root, &["cat-file", "--batch-check"], hashes)?;
        let output = String::from_utf8(output)?;
        let size = |line: &str| line.rsplit_once(" blob ")?.1.parse().ok();
        Ok(output.lines().map(size).collect())
    }

    fn index(&mut self, blobs: &[(&str, Lang)], today: i64) -> Result<()> {
        if blobs.is_empty() {
            return Ok(());
        }
        let hashes: Vec<&str> = blobs.iter().map(|(hash, _)| *hash).collect();
        let texts = self.contents(&hashes)?;
        let blobs = blobs.iter().zip(texts);
        let parsed: Vec<_> = blobs
            .filter_map(|((hash, lang), text)| Some((*hash, *lang, entries(&text?, *lang))))
            .collect();
        self.save(&parsed, today)
    }

    /// Saves what another process has not saved in the meantime.
    fn save(&mut self, blobs: &[(&str, Lang, Vec<Entry>)], today: i64) -> Result<()> {
        let change = self.change()?;
        for (hash, lang, entries) in blobs {
            let added = change
                .prepare_cached(
                    "INSERT OR IGNORE INTO blobs (hash, language, used) VALUES (?, ?, ?)",
                )?
                .execute(params![hash, lang.name(), today])?;
            if added == 0 {
                continue;
            }
            let blob = change.last_insert_rowid();
            let mut row = change
                .prepare_cached("INSERT INTO definitions VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)")?;
            for entry in entries {
                row.execute(params![
                    blob,
                    entry.name,
                    entry.parents,
                    entry.kind,
                    entry.depth,
                    entry.lines.start(),
                    entry.lines.end(),
                    entry.signature,
                    entry.is_test,
                ])?;
            }
        }
        Ok(change.commit()?)
    }

    /// The contents of `blobs`, each `None` when the repository lacks it.
    fn contents(&self, blobs: &[&str]) -> Result<Vec<Option<String>>> {
        if blobs.is_empty() {
            return Ok(Vec::new());
        }
        let hashes = blobs.iter().map(|hash| format!("{hash}\n")).collect();
        let output = git(&self.root, &["cat-file", "--batch"], hashes)?;
        let mut rest = output.as_slice();
        let mut contents = Vec::new();
        while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
            let header = String::from_utf8_lossy(&rest[..end]);
            rest = &rest[end + 1..];
            let size = header.rsplit_once(" blob ").map(|(_, size)| size.parse());
            let Some(size) = size.transpose()? else {
                contents.push(None);
                continue;
            };
            let (text, after) = rest.split_at_checked(size).context("Git stopped early")?;
            contents.push(Some(String::from_utf8_lossy(text).into_owned()));
            rest = after.strip_prefix(b"\n").unwrap_or(after);
        }
        Ok(contents)
    }

    /// Everything named `name` in `files`, by path and line.
    pub(crate) fn named(&self, files: &Files, name: &str) -> Result<Vec<(String, Entry)>> {
        let question = "SELECT name, parents, kind, depth, first, last, signature, is_test, hash,
            language FROM definitions JOIN blobs ON id = blob WHERE name = ?";
        let mut statement = self.db.prepare_cached(question)?;
        let mut rows = statement.query([name])?;
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            let (hash, language): (String, String) = (row.get(8)?, row.get(9)?);
            let mut holders = files.holders.get(&hash).into_iter().flatten();
            if let Some((_, path)) = holders.find(|(lang, _)| lang.name() == language) {
                found.push((path.clone(), entry(row)?));
            }
        }
        for (path, changed) in &files.changed {
            let entries = changed.entries.iter().filter(|entry| entry.name == name);
            found.extend(entries.map(|entry| (path.clone(), entry.clone())));
        }
        found.sort_by(|(a, x), (b, y)| (a, x.lines.start()).cmp(&(b, y.lines.start())));
        Ok(found)
    }

    /// What `path` defines, in the order of the file.
    pub(crate) fn defined_in(&self, files: &Files, path: &str) -> Result<Vec<Entry>> {
        if let Some(changed) = files.changed.get(path) {
            return Ok(changed.entries.clone());
        }
        let (Some(hash), Some(lang)) = (files.blobs.get(path), language(path)) else {
            return Ok(Vec::new());
        };
        let question = "SELECT name, parents, kind, depth, first, last, signature, is_test
            FROM definitions WHERE blob = (SELECT id FROM blobs WHERE hash = ? AND language = ?)
            ORDER BY rowid";
        let mut statement = self.db.prepare_cached(question)?;
        let rows = statement.query_map([hash, lang.name()], entry)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The texts of `paths`, as they were when `files` was made.
    pub(crate) fn texts(
        &self,
        files: &Files,
        paths: &BTreeSet<&str>,
    ) -> Result<HashMap<String, String>> {
        let mut texts = HashMap::new();
        let mut stored = Vec::new();
        for path in paths {
            match (files.changed.get(*path), files.blobs.get(*path)) {
                (Some(changed), _) => {
                    texts.insert(path.to_string(), changed.text.clone());
                }
                (None, Some(hash)) => stored.push((*path, hash.as_str())),
                (None, None) => {}
            }
        }
        let hashes: Vec<&str> = stored.iter().map(|(_, hash)| *hash).collect();
        for ((path, _), text) in stored.iter().zip(self.contents(&hashes)?) {
            texts.extend(text.map(|text| (path.to_string(), text)));
        }
        Ok(texts)
    }
}

fn language(path: &str) -> Option<Lang> {
    let extension = Path::new(path).extension()?.to_str()?;
    Lang::from_extension(extension).filter(|lang| lang.has_definitions())
}

fn entry(row: &rusqlite::Row) -> rusqlite::Result<Entry> {
    Ok(Entry {
        name: row.get(0)?,
        parents: row.get(1)?,
        kind: row.get(2)?,
        depth: row.get(3)?,
        lines: row.get(4)?..=row.get(5)?,
        signature: row.get(6)?,
        is_test: row.get(7)?,
    })
}

/// What `text` defines.
fn entries(text: &str, lang: Lang) -> Vec<Entry> {
    let Some(found) = ocean_ast::definitions(text, lang) else {
        return Vec::new();
    };
    let entry = |item: ocean_ast::Definition| Entry {
        name: item.name,
        parents: item.parents.join(" "),
        kind: item.kind.to_string(),
        depth: item.depth,
        lines: item.lines,
        signature: (!found.has_errors).then_some(item.signature),
        is_test: item.is_test,
    };
    found.items.into_iter().map(entry).collect()
}

/// A tracked file whose content on disk is not the listed one. `None` when it is
/// gone, or a link leads to it: that may leave the repository.
fn read_changed(root: &Path, path: &str) -> Option<Changed> {
    let file = root.join(path);
    if file.canonicalize().ok()? != file || !file.is_file() {
        return None;
    }
    let mut changed = Changed::default();
    if let Some(lang) = language(path) {
        if file.metadata().ok()?.len() <= MAX_FILE_BYTES {
            changed.text = String::from_utf8_lossy(&std::fs::read(&file).ok()?).into_owned();
            changed.entries = entries(&changed.text, lang);
        }
    }
    Some(changed)
}

/// The path and the blob of each plain file in a list from `ls-files -s` or
/// `ls-tree -r`: the mode comes first, and the id is the longest word before the
/// tab.
fn records(output: &[u8]) -> impl Iterator<Item = (String, String)> + '_ {
    texts(output).filter_map(|record| {
        let (about, path) = record.split_once('\t')?;
        let hash = about.split(' ').max_by_key(|word| word.len())?;
        about
            .starts_with("100")
            .then(|| (path.to_string(), hash.to_string()))
    })
}

/// Open the index file, readable by its owner only, and make it one of this
/// version.
fn open(file: &Path) -> Result<Connection> {
    match connect(file) {
        Err(error) if is_damaged(&error) => {
            remove(file);
            Ok(connect(file)?)
        }
        result => Ok(result?),
    }
}

fn connect(file: &Path) -> rusqlite::Result<Connection> {
    let mut options = std::fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    // If this fails, opening the index says why.
    let _ = options.open(file);
    let mut db = Connection::open(file)?;
    db.busy_timeout(BUSY_LIMIT)?;
    db.pragma_update(None, "foreign_keys", true)?;
    let version = |db: &Connection| -> rusqlite::Result<i64> {
        db.pragma_query_value(None, "user_version", |row| row.get(0))
    };
    if version(&db)? != VERSION {
        let change = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Another process may just have done the same.
        if version(&change)? != VERSION {
            change.execute_batch(SCHEMA)?;
            change.pragma_update(None, "user_version", VERSION)?;
        }
        change.commit()?;
    }
    Ok(db)
}

fn is_damaged(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
    )
}

fn remove(file: &Path) {
    let _ = std::fs::remove_file(file);
    let _ = std::fs::remove_file(file.with_extension("db-journal"));
}

/// Remove the indexes in `folder` that nobody used for so long, but not `own`. An index
/// in use is written to every day, and Ocean makes a new one when somebody needs it.
pub fn remove_unused(folder: &Path, limit: Duration, own: Option<&Path>) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        let name = path.file_stem().unwrap_or_default().as_encoded_bytes();
        let is_index = name.len() == 64
            && name.iter().all(u8::is_ascii_hexdigit)
            && path.extension().is_some_and(|extension| extension == "db");
        let modified = entry.metadata().and_then(|metadata| metadata.modified());
        let age = modified.ok().and_then(|time| time.elapsed().ok());
        if is_index && Some(&*path) != own && age.is_some_and(|age| age > limit) {
            remove(&path);
        }
    }
}

fn today() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    (since.unwrap_or_default().as_secs() / (24 * 60 * 60)) as i64
}
