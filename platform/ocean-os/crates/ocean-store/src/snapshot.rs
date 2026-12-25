//! Copies of Ocean's data that can be read without Ocean.
//!
//! A copy is one folder, `<number>-<UTC time>`. Every file in it is gzipped, and
//! `list.json.gz` gives the size and SHA-256 of what each one unpacks to. A file
//! that did not change is a hard link to the copy before.
//!
//! A copy exists only after its final rename; unfinished work stands in
//! `partial`. A round that finds nothing new makes no copy, so `last-check` holds
//! the time of the last round, and below it one line for everything that round
//! could not read. `restore` puts a copy back.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Display;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use chrono::{DateTime, NaiveDateTime, TimeDelta, Utc};
use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

mod restore;
mod second_disk;
#[cfg(test)]
mod tests;

pub use restore::{refuse_unfinished_restore, unpack, Item, Ready, Restore, Restored};

/// The database with the keys of shared rooms, which stay off the second disk.
pub const ROOMS_DATABASE: &str = "rooms.db";

const PARTIAL: &str = "partial";
const LAST_CHECK: &str = "last-check";
const LIST: &str = "list.json.gz";
/// No colons: Windows does not allow them in a name.
const TIME: &str = "%Y-%m-%dT%H-%M-%SZ";
/// The coarsest step in which a file system counts time.
const TICK: TimeDelta = TimeDelta::seconds(2);

/// One item of the data to copy.
pub struct Source {
    /// Its name in the copy.
    pub name: &'static str,
    pub path: PathBuf,
    pub kind: Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    /// Everything in it. Links are not followed.
    Folder,
    /// Like `Folder`, but people put files in it, so `leave_out` has a say.
    FilteredFolder,
    Database,
    /// A database so large that one copy a day is enough.
    DailyDatabase,
}

/// What a round leaves behind.
#[derive(Debug)]
pub struct Round {
    /// The newest copy, made by this round or not. `None` without any data.
    pub copy: Option<PathBuf>,
    /// What could not be read, one line each. The copy has the last good version
    /// of it.
    pub problems: Vec<String>,
}

/// The copies of one data folder.
pub struct Copies {
    root: PathBuf,
    sources: Vec<Source>,
    /// Which files and folders of a `FilteredFolder` never belong in a copy.
    leave_out: fn(&Path) -> bool,
    databases: HashMap<&'static str, OpenDatabase>,
}

impl Copies {
    pub fn new(root: PathBuf, sources: Vec<Source>, leave_out: fn(&Path) -> bool) -> Self {
        Self {
            root,
            sources,
            leave_out,
            databases: HashMap::new(),
        }
    }

    /// How long ago the last round was. `None` without one, or when the clock was
    /// set back since.
    pub fn since_last_check(&self) -> Option<Duration> {
        (Utc::now() - last_check(&self.root)?.time).to_std().ok()
    }

    /// How long ago the newest copy was made. `None` without one, or when the clock
    /// was set back since.
    pub fn since_newest(&self) -> Option<Duration> {
        let newest = finished(&self.root).ok()?.into_iter().next()?;
        (Utc::now() - newest.time).to_std().ok()
    }

    /// Makes a copy if anything changed since the newest one, and removes the
    /// copies that are no longer kept. `all` includes the daily databases.
    /// `stop` ends the round early, without a copy.
    pub fn round(&mut self, all: bool, stop: &dyn Fn() -> bool) -> Result<Round> {
        self.round_at(Utc::now(), all, stop)
    }

    fn round_at(
        &mut self,
        now: DateTime<Utc>,
        all: bool,
        stop: &dyn Fn() -> bool,
    ) -> Result<Round> {
        let mut last_check = lock(&self.root, stop)?;
        refuse_unfinished_restore(&self.root)?;
        let work = Work::new(&self.root)?;
        let copies = finished(&self.root)?;
        let before = copies
            .first()
            .and_then(|copy| Before::read(&copy.path).ok())
            .unwrap_or_default();
        let mut draft = Draft::new(work.0.join("copy"), before, now, stop);

        // Databases first. A room's file is on disk before the room names it, so
        // every file that a copied database names is still to be listed.
        for source in &self.sources {
            if matches!(source.kind, Kind::Database | Kind::DailyDatabase) {
                draft.database(source, all, &mut self.databases, &work)?;
            }
        }
        for source in &self.sources {
            match source.kind {
                Kind::Folder => draft.folder(source.name, &source.path, |_| false)?,
                Kind::FilteredFolder => {
                    draft.folder(source.name, &source.path, self.leave_out)?;
                }
                Kind::File => match fs::metadata(&source.path) {
                    Ok(meta) => draft.file(source.name, &source.path, &meta)?,
                    Err(error) => draft.unreadable(source.name, &error),
                },
                Kind::Database | Kind::DailyDatabase => {}
            }
        }
        if draft.complete()? {
            let number = copies.first().map_or(1, |copy| copy.number + 1);
            let copy = format!("{number:06}-{}", now.format(TIME));
            let copy = self.root.join(copy);
            fs::rename(&draft.folder, &copy)
                .and_then(|()| sync_folder(&self.root))
                .with_context(|| format!("creating {}", copy.display()))?;
            for old in outdated(&finished(&self.root)?) {
                work.remove_copy(&old.path)?;
            }
        }
        last_check.set_len(0)?;
        writeln!(last_check, "{}", now.to_rfc3339())?;
        for problem in &draft.problems {
            writeln!(last_check, "{problem}")?;
        }
        Ok(Round {
            copy: finished(&self.root)?.into_iter().next().map(|c| c.path),
            problems: draft.problems,
        })
    }
}

/// Removes the copies from before `cutoff`, but never the newest one.
pub fn remove_before(root: &Path, cutoff: DateTime<Utc>, stop: &dyn Fn() -> bool) -> Result<()> {
    if !root.exists() {
        return Ok(());
    }
    let _lock = lock(root, stop)?;
    refuse_unfinished_restore(root)?;
    let work = Work::new(root)?;
    for copy in finished(root)?.iter().skip(1) {
        if copy.time < cutoff && !stop() {
            work.remove_copy(&copy.path)?;
        }
    }
    Ok(())
}

/// The last round, as `last-check` has it.
pub struct LastCheck {
    pub time: DateTime<Utc>,
    /// What it could not read, one line each.
    pub problems: Vec<String>,
}

/// `None` before the first round has ended.
pub fn last_check(root: &Path) -> Option<LastCheck> {
    let text = fs::read_to_string(root.join(LAST_CHECK)).ok()?;
    let mut lines = text.lines();
    Some(LastCheck {
        time: lines.next()?.parse().ok()?,
        problems: lines.map(str::to_owned).collect(),
    })
}

/// `list.json.gz` of a copy.
#[derive(Default, Serialize, Deserialize)]
struct List {
    started: DateTime<Utc>,
    files: BTreeMap<String, Entry>,
}

/// A file as it was when it was copied.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Entry {
    size: u64,
    sha256: String,
    /// For a database, when it was copied.
    modified: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    executable: bool,
}

/// The copy before, which unchanged files are linked to.
#[derive(Default)]
struct Before {
    folder: PathBuf,
    list: List,
}

impl Before {
    fn read(folder: &Path) -> Result<Self> {
        let list = GzDecoder::new(File::open(folder.join(LIST))?);
        Ok(Self {
            folder: folder.to_owned(),
            list: serde_json::from_reader(io::BufReader::new(list))?,
        })
    }

    /// `None` too when the file was taken out of the copy by hand.
    fn entry(&self, name: &str) -> Option<&Entry> {
        let entry = self.list.files.get(name)?;
        packed(&self.folder, name).is_file().then_some(entry)
    }
}

/// A copy in the making.
struct Draft<'a> {
    folder: PathBuf,
    before: Before,
    now: DateTime<Utc>,
    stop: &'a dyn Fn() -> bool,
    files: BTreeMap<String, Entry>,
    /// Those of `files` that the copy before does not have as they are now. The
    /// others are linked at the end, so that a round without changes writes
    /// nothing.
    changed: BTreeSet<String>,
    /// Files of which the copy before has no version. They come last, because one
    /// of them can need the place of a file that is already in the copies.
    added: Vec<(String, PathBuf)>,
    problems: Vec<String>,
}

impl<'a> Draft<'a> {
    fn new(
        folder: PathBuf,
        before: Before,
        now: DateTime<Utc>,
        stop: &'a dyn Fn() -> bool,
    ) -> Self {
        Self {
            folder,
            before,
            now,
            stop,
            files: BTreeMap::new(),
            changed: BTreeSet::new(),
            added: Vec::new(),
            problems: Vec::new(),
        }
    }

    /// Takes `name` over from the copy before, if that has it.
    fn keep(&mut self, name: &str) {
        if let Some(entry) = self.before.entry(name) {
            self.files.insert(name.to_owned(), entry.clone());
        }
    }

    /// `name`, a file or a folder, cannot be read. One that is gone is no longer
    /// part of the data. Otherwise the copy keeps its last good version.
    fn unreadable(&mut self, name: &str, error: &io::Error) {
        if error.kind() != ErrorKind::NotFound {
            self.problem(name, error);
        }
    }

    fn problem(&mut self, name: &str, what: impl Display) {
        let line = format!("{name}: {what}").replace('\n', " ");
        self.problems.push(line);
        let inside = format!("{name}/");
        let known: Vec<String> = self
            .before
            .list
            .files
            .keys()
            .filter(|file| *file == name || file.starts_with(&inside))
            .cloned()
            .collect();
        for file in known {
            self.keep(&file);
        }
    }

    fn folder(&mut self, name: &str, path: &Path, leave_out: fn(&Path) -> bool) -> Result<()> {
        let mut folders = vec![(name.to_owned(), path.to_owned())];
        while let Some((name, path)) = folders.pop() {
            let entries = fs::read_dir(&path).and_then(|all| all.collect::<io::Result<Vec<_>>>());
            let entries = match entries {
                Ok(entries) => entries,
                Err(error) => {
                    self.unreadable(&name, &error);
                    continue;
                }
            };
            for entry in entries {
                let path = entry.path();
                if leave_out(&path) {
                    continue;
                }
                let name = format!("{name}/{}", entry.file_name().to_string_lossy());
                if entry.file_name().to_str().is_none() {
                    self.problem(&name, "its name is not valid text");
                    continue;
                }
                match entry.metadata() {
                    Ok(meta) if meta.is_dir() => folders.push((name, path)),
                    Ok(meta) => self.file(&name, &path, &meta)?,
                    Err(error) => self.unreadable(&name, &error),
                }
            }
        }
        Ok(())
    }

    /// `listed` describes the file as the folder lists it. Anything else, such
    /// as a link or a socket, is no part of the copy.
    fn file(&mut self, name: &str, path: &Path, listed: &Metadata) -> Result<()> {
        if !listed.is_file() {
            return Ok(());
        }
        let Some(old) = self.before.entry(name) else {
            self.added.push((name.to_owned(), path.to_owned()));
            return Ok(());
        };
        let modified = DateTime::<Utc>::from(listed.modified()?);
        let same = old.size == listed.len()
            && old.modified == modified
            && old.executable == executable(listed);
        // A file that changed just before it was read can change again without
        // its time showing it. Such a file is read once more.
        let settled = modified + TICK <= self.before.list.started;
        if same && settled {
            self.files.insert(name.to_owned(), old.clone());
            return Ok(());
        }
        self.read(name, path)
    }

    fn read(&mut self, name: &str, path: &Path) -> Result<()> {
        // Chats are replaced by a rename, so the open file may be another one
        // than the listed one. Its own time is the one that counts.
        match File::open(path).and_then(|file| Ok((file.metadata()?, file))) {
            Ok((meta, file)) => {
                let modified = meta.modified()?.into();
                self.pack(name, file, modified, executable(&meta))?;
            }
            Err(error) => self.unreadable(name, &error),
        }
        Ok(())
    }

    /// Gzips `from` as `name` and returns the SHA-256 of what it read. `None`
    /// when `from` could not be read; an error when the copy could not be written.
    fn pack(
        &mut self,
        name: &str,
        mut from: File,
        modified: DateTime<Utc>,
        executable: bool,
    ) -> Result<Option<String>> {
        let to = packed(&self.folder, name);
        let file = match new_file(&to, executable) {
            Err(error) if unusable_name(&error) => {
                self.problem(name, error);
                return Ok(None);
            }
            file => file.with_context(|| format!("creating {}", to.display()))?,
        };
        let mut gzip = GzEncoder::new(file, Compression::default());
        let mut sha256 = Sha256::new();
        let mut size = 0;
        let mut buffer = vec![0; 64 * 1024];
        loop {
            self.continues()?;
            match from.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    sha256.update(&buffer[..read]);
                    size += read as u64;
                    gzip.write_all(&buffer[..read])
                        .with_context(|| format!("writing {}", to.display()))?;
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => {
                    fs::remove_file(&to)?;
                    self.problem(name, error);
                    return Ok(None);
                }
            }
        }
        let sha256 = format!("{:x}", sha256.finalize());
        let same = |old: &Entry| old.sha256 == sha256 && old.executable == executable;
        if self.before.entry(name).is_some_and(same) {
            fs::remove_file(&to)?;
        } else {
            // `gunzip` gives the file the time of the packed one.
            gzip.finish()
                .and_then(|file| file.set_modified(modified.into()).map(|()| file))
                .and_then(|file| file.sync_all())
                .with_context(|| format!("writing {}", to.display()))?;
            self.changed.insert(name.to_owned());
        }
        let entry = Entry {
            size,
            sha256: sha256.clone(),
            modified,
            executable,
        };
        self.files.insert(name.to_owned(), entry);
        Ok(Some(sha256))
    }

    fn database(
        &mut self,
        source: &Source,
        all: bool,
        open: &mut HashMap<&'static str, OpenDatabase>,
        work: &Work,
    ) -> Result<()> {
        let meta = match fs::metadata(&source.path) {
            Ok(meta) => meta,
            Err(error) => {
                self.unreadable(source.name, &error);
                return Ok(());
            }
        };
        let today = TimeDelta::zero()..TimeDelta::days(1);
        let recent = self
            .before
            .entry(source.name)
            .is_some_and(|old| today.contains(&(self.now - old.modified)));
        if source.kind == Kind::DailyDatabase && recent && !all {
            self.keep(source.name);
            return Ok(());
        }
        let backup = work.0.join("database");
        match self.back_up(source, file_id(&meta), open, &backup) {
            Ok(None) => self.keep(source.name),
            Ok(Some(version)) => {
                let sha256 = self.pack(source.name, File::open(&backup)?, self.now, false)?;
                fs::remove_file(&backup)?;
                if let Some(database) = open.get_mut(source.name) {
                    database.last = sha256.map(|sha256| (version, sha256));
                }
            }
            Err(error) => {
                let _ = fs::remove_file(&backup);
                self.problem(source.name, format!("{error:#}"));
            }
        }
        Ok(())
    }

    /// Backs `source` up into the new file `to` and returns its `data_version`,
    /// or `None` when the copy before still has it as it is now.
    fn back_up(
        &self,
        source: &Source,
        file: Option<(u64, u64)>,
        open: &mut HashMap<&'static str, OpenDatabase>,
        to: &Path,
    ) -> Result<Option<i64>> {
        if open.get(source.name).is_none_or(|known| known.file != file) {
            open.insert(source.name, OpenDatabase::open(&source.path, file)?);
        }
        let database = &open[source.name];
        // Read first: a change during the backup is then copied again next time.
        let version = database
            .connection
            .pragma_query_value(None, "data_version", |row| row.get(0))?;
        let same = database.last.as_ref().is_some_and(|(last, sha256)| {
            let old = self.before.entry(source.name);
            *last == version && old.is_some_and(|old| old.sha256 == *sha256)
        });
        if same {
            return Ok(None);
        }
        private_folder(to.parent().unwrap_or(to))?;
        database.back_up(to)?;
        Ok(Some(version))
    }

    /// Links what did not change, packs what was added and writes the list.
    /// `false` when the copy would hold the same as the one before.
    fn complete(&mut self) -> Result<bool> {
        let before = self.before.list.files.len();
        if self.added.is_empty() && self.changed.is_empty() && self.files.len() == before {
            return Ok(false);
        }
        let mut files = BTreeMap::new();
        for (name, entry) in std::mem::take(&mut self.files) {
            if self.changed.contains(&name) || self.link(&name)? {
                files.insert(name, entry);
            }
        }
        for (name, path) in std::mem::take(&mut self.added) {
            self.read(&name, &path)?;
            files.extend(self.files.remove_entry(&name));
        }
        if self.changed.is_empty() && files.len() == before {
            return Ok(false);
        }
        ensure!(!files.is_empty(), "all of the data is gone");
        let started = self.now;
        write_list(&self.folder, &List { started, files })?;
        Ok(true)
    }

    /// `false` when another file of this copy has the place of `name`.
    fn link(&mut self, name: &str) -> Result<bool> {
        self.continues()?;
        let to = packed(&self.folder, name);
        let linked = private_folder(to.parent().unwrap_or(&to))
            .and_then(|()| fs::hard_link(packed(&self.before.folder, name), &to));
        match linked {
            Err(error) if unusable_name(&error) => {
                self.problems.push(format!("{name}: {error}"));
                Ok(false)
            }
            linked => linked
                .map(|()| true)
                .with_context(|| format!("linking {}", to.display())),
        }
    }

    fn continues(&self) -> Result<()> {
        ensure!(!(self.stop)(), "stopped before the copy was complete");
        Ok(())
    }
}

/// A database that stays open between rounds: `PRAGMA data_version` tells
/// whether it changed, but only to a connection that asked before.
struct OpenDatabase {
    connection: Connection,
    /// Tells the open file from another one that took its place.
    file: Option<(u64, u64)>,
    /// `data_version` and SHA-256 of the last backup.
    last: Option<(i64, String)>,
}

impl OpenDatabase {
    fn open(path: &Path, file: Option<(u64, u64)>) -> rusqlite::Result<Self> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        Ok(Self {
            connection: Connection::open_with_flags(path, flags)?,
            file,
            last: None,
        })
    }

    /// Only SQLite may open a database file that this process uses: closing it
    /// after an ordinary read would drop SQLite's locks on it.
    fn back_up(&self, to: &Path) -> Result<()> {
        let mut copy = Connection::open(to)?;
        copy.pragma_update(None, "synchronous", "OFF")?;
        let step = Backup::new(&self.connection, &mut copy)?.step(-1)?;
        ensure!(step == StepResult::Done, "another program is writing to it");
        let check: String = copy.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
        ensure!(check == "ok", "it is damaged: {check}");
        copy.close().map_err(|(_, error)| error)?;
        Ok(())
    }
}

/// `partial`, where everything unfinished stands. One folder is then all there
/// is to clear, after a failure and after a program that was killed.
struct Work(PathBuf);

impl Work {
    fn new(root: &Path) -> Result<Self> {
        let work = Self(root.join(PARTIAL));
        match fs::remove_dir_all(&work.0) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                Err(error).with_context(|| format!("removing {}", work.0.display()))
            }
            _ => Ok(work),
        }
    }

    /// Moves a folder here first, so that half of it never looks whole.
    fn remove(&self, folder: &Path) -> std::io::Result<()> {
        gone(fs::remove_dir_all(&self.0))?;
        fs::rename(folder, &self.0)?;
        fs::remove_dir_all(&self.0)
    }

    /// The same for a finished copy. A full APFS disk has no room for a new name. There
    /// the copy goes where it is, and its list goes first: nothing is restored from a
    /// copy without one. If this is interrupted, the rest keeps its name and goes with
    /// the next old copies.
    fn remove_copy(&self, copy: &Path) -> Result<()> {
        match self.remove(copy) {
            Err(error) if error.kind() == ErrorKind::StorageFull => {
                gone(fs::remove_file(copy.join(LIST))).and_then(|()| fs::remove_dir_all(copy))
            }
            removed => removed,
        }
        .with_context(|| format!("removing {}", copy.display()))
    }
}

/// Whether it was there or not.
fn gone(removed: std::io::Result<()>) -> std::io::Result<()> {
    match removed {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A copy that is complete, known by its name.
#[derive(Debug, Clone, PartialEq)]
pub struct Finished {
    pub number: u64,
    pub time: DateTime<Utc>,
    pub path: PathBuf,
}

/// All copies, newest first. The number orders them, because a clock can be set
/// back.
pub fn finished(root: &Path) -> Result<Vec<Finished>> {
    let mut copies = Vec::new();
    let entries = match fs::read_dir(root) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(copies),
        entries => entries.with_context(|| format!("reading {}", root.display()))?,
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let parts = name.to_str().and_then(|name| name.split_once('-'));
        let Some((number, time)) = parts else {
            continue;
        };
        let time = NaiveDateTime::parse_from_str(time, TIME);
        if let (Ok(number), Ok(time)) = (number.parse(), time) {
            copies.push(Finished {
                number,
                time: time.and_utc(),
                path: entry.path(),
            });
        }
    }
    copies.sort_by_key(|copy| Reverse(copy.number));
    Ok(copies)
}

impl Finished {
    /// How many bytes it unpacks to.
    pub fn size(&self) -> Result<u64> {
        let files = Before::read(&self.path)?.list.files;
        Ok(files.values().map(|file| file.size).sum())
    }
}

/// The copies to remove. Kept are all from the two hours before the newest one,
/// the last of each of the 24 newest hours and the last of each of the 14 newest
/// days. Only hours and days with a copy count, so neither a long pause nor a
/// wrong clock empties the history.
fn outdated(copies: &[Finished]) -> Vec<Finished> {
    let mut hours = HashSet::new();
    let mut days = HashSet::new();
    let mut outdated = Vec::new();
    for copy in copies {
        let recent = (copies[0].time - copy.time).abs() <= TimeDelta::hours(2);
        let hour = copy.time.timestamp().div_euclid(60 * 60);
        let last_of_hour = hours.len() < 24 && hours.insert(hour);
        let last_of_day = days.len() < 14 && days.insert(copy.time.date_naive());
        if !(recent || last_of_hour || last_of_day) {
            outdated.push(copy.clone());
        }
    }
    outdated
}

/// Waits until no other program works on these copies.
fn lock(root: &Path, stop: &dyn Fn() -> bool) -> Result<File> {
    private_folder(root)?;
    let path = root.join(LAST_CHECK);
    let mut options = private();
    let file = options.create(true).truncate(false).open(&path);
    let file = file.with_context(|| format!("opening {}", path.display()))?;
    loop {
        match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => return Ok(file),
            Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
                ensure!(!stop(), "stopped while another program was copying");
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) => {
                return Err(error).with_context(|| format!("locking {}", path.display()));
            }
        }
    }
}

fn packed(folder: &Path, name: &str) -> PathBuf {
    folder.join(format!("{name}.gz"))
}

/// True for a name that is too long with `.gz`, or that is taken: a folder can be
/// called like a packed file, and not every disk tells `a` from `A`.
fn unusable_name(error: &io::Error) -> bool {
    use ErrorKind::{AlreadyExists, InvalidFilename, NotADirectory};
    matches!(
        error.kind(),
        AlreadyExists | InvalidFilename | NotADirectory
    )
}

fn write_list(folder: &Path, list: &List) -> Result<()> {
    let to = folder.join(LIST);
    let write = || -> Result<()> {
        let mut gzip = GzEncoder::new(new_file(&to, false)?, Compression::default());
        gzip.write_all(&serde_json::to_vec_pretty(list)?)?;
        Ok(gzip.finish()?.sync_all()?)
    };
    write().with_context(|| format!("writing {}", to.display()))
}

/// A new file that only this account can read, in a folder of the same kind.
fn new_file(path: &Path, executable: bool) -> io::Result<File> {
    if let Some(folder) = path.parent() {
        private_folder(folder)?;
    }
    let mut options = private();
    #[cfg(unix)]
    if executable {
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o700);
    }
    #[cfg(not(unix))]
    let _ = executable;
    options.create_new(true).open(path)
}

fn private() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

fn private_folder(path: &Path) -> io::Result<()> {
    let mut folder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
    folder.recursive(true).create(path)
}

/// Makes a rename in `folder` survive a power cut.
fn sync_folder(folder: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(folder)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = folder;
    Ok(())
}

#[cfg(unix)]
fn executable(meta: &Metadata) -> bool {
    std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o100 != 0
}

#[cfg(not(unix))]
fn executable(_meta: &Metadata) -> bool {
    false
}

#[cfg(unix)]
fn file_id(meta: &Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_id(_meta: &Metadata) -> Option<(u64, u64)> {
    None
}
