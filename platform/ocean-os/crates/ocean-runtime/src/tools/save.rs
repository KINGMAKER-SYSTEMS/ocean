//! The one way in which a tool saves files: every file whole or not at all, all files
//! of a call or none of them, and never over a change that the tool has not seen.
//!
//! The new text is written to a file beside the target, which then changes places with
//! it in one step. So the old file is still there: it is compared once more with what
//! the tool had read, and it goes back when it was changed in the last moment or when a
//! later file of the same call fails. A file that gets another name in the same call
//! ([`Move`]) gets it last, when all texts are in their places.
//!
//! Where no other file can stand in for the target, the target is written in place, and
//! only a crash can then leave a part of the new text: in a folder that takes no new
//! file, for a file of another person, and for one that is mounted by itself. The old
//! text waits in the temporary folder meanwhile.
//!
//! Windows has no such exchange and no folder handles here: the file beside takes the
//! place of the target in one step too, but the new file has the rights that its folder
//! gives, and a link that is put in the way between the last check and that step is
//! only noticed after it.

use std::collections::hash_map::DefaultHasher;
use std::ffi::{OsStr, OsString};
use std::fs::{File, Permissions};
use std::hash::{Hash, Hasher};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ocean_ast::{syntax_error, Lang};

use crate::private_files::resolve_lossy;
use crate::progress::ToolProgress;

mod folder;
mod moving;
#[cfg(all(test, unix))]
mod tests;

pub use folder::is_unfinished;
pub(crate) use folder::remove_if_left_behind;
use folder::{is_gone, Folder};
pub use moving::Move;
use moving::Moving;

/// How long the look for new syntax errors may take, for all files of a call.
const SYNTAX_TIME: Duration = Duration::from_millis(200);

/// Saves of the same file wait for each other. Two files can share a lock.
static LOCKS: [Mutex<()>; 64] = [const { Mutex::new(()) }; 64];

/// A file as a tool found it. What the tool makes of it can only be saved while the
/// file is still like this.
#[derive(Debug, Clone)]
pub struct Found {
    /// What the model calls it.
    shown: String,
    /// Where it is, all links followed.
    path: PathBuf,
    /// `None` when there is no such file.
    bytes: Option<Vec<u8>>,
}

impl Found {
    /// Reads the file at `path`, which the model calls `shown`. Links are followed
    /// here and never again.
    pub async fn at(path: &Path, shown: impl Into<String>) -> io::Result<Self> {
        let (path, shown) = (path.to_owned(), shown.into());
        in_background(move || {
            let path = path.canonicalize()?;
            let kind = path.metadata()?.file_type();
            if !kind.is_file() && !kind.is_dir() {
                return Err(io::Error::other("it is not a regular file"));
            }
            let bytes = Some(std::fs::read(&path)?);
            Ok(Self { shown, path, bytes })
        })
        .await?
    }

    /// Like [`at`](Self::at), for a tool that can also create the file.
    pub(crate) async fn at_or_missing(path: &Path, shown: &str) -> io::Result<Self> {
        match Self::at(path, shown).await {
            Err(error) if is_gone(&error) => {
                let path = std::path::absolute(path)?;
                Ok(Self {
                    shown: shown.to_owned(),
                    path: in_background(move || resolve_lossy(&path, |_| {})).await?,
                    bytes: None,
                })
            }
            found => found,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn bytes(&self) -> Option<&[u8]> {
        self.bytes.as_deref()
    }

    pub fn text(&self) -> io::Result<&str> {
        std::str::from_utf8(self.bytes().unwrap_or_default())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "it is not valid UTF-8"))
    }
}

/// Why nothing was saved.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SaveError {
    #[error("{0}: it changed while you were editing; nothing was written. Read it again.")]
    Changed(String),
    /// Also says so when a file could not be put back.
    #[error("{0}")]
    Failed(String),
}

impl From<SaveError> for String {
    fn from(error: SaveError) -> Self {
        error.to_string()
    }
}

/// Saves the new text of each file and reports the files to `progress`. Returns what the
/// model should know about them. When this is dropped, either everything is saved and
/// reported by then, or nothing will be.
pub async fn save_all(
    files: Vec<(Found, String)>,
    progress: &ToolProgress,
) -> Result<Vec<String>, SaveError> {
    save_all_and_move(files, None, progress).await
}

/// [`save_all`], and then the file of `moved` gets its new name. If it cannot, no text is
/// saved either.
pub async fn save_all_and_move(
    files: Vec<(Found, String)>,
    moved: Option<Move>,
    progress: &ToolProgress,
) -> Result<Vec<String>, SaveError> {
    let call = Call::default();
    let (is_over, progress) = (call.0.clone(), progress.clone());
    in_background(move || save(&files, moved.as_ref(), &progress, &is_over, &mut |_| {}))
        .await
        .unwrap_or_else(|error| Err(SaveError::Failed(error.to_string())))
}

/// `answer` followed by what [`save_all`] returned.
pub fn with_notes(answer: String, notes: &[String]) -> String {
    let notes = notes.iter().map(|note| format!("\n{note}"));
    answer + &notes.collect::<String>()
}

/// Whether the first lines of a file say that a program writes it.
pub(super) fn is_generated(text: &str) -> bool {
    text.lines().take(10).any(|line| {
        let line = line.to_ascii_lowercase();
        line.contains("@generated") || line.contains("do not edit")
    })
}

async fn in_background<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> io::Result<T> {
    Ok(tokio::task::spawn_blocking(work).await?)
}

/// A call that waits for its save, and whether it is over. Dropping it waits for
/// renames that have begun: a call that was stopped changes nothing later.
#[derive(Default)]
struct Call(Arc<Mutex<bool>>);

impl Drop for Call {
    fn drop(&mut self) {
        *lock(&self.0) = true;
    }
}

/// The moments in which somebody else can interfere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// All new texts are on the disk, and nothing is compared yet.
    Check,
    /// All files are as they were found.
    Rename,
}

fn save(
    files: &[(Found, String)],
    moved: Option<&Move>,
    progress: &ToolProgress,
    is_over: &Mutex<bool>,
    before: &mut dyn FnMut(Step),
) -> Result<Vec<String>, SaveError> {
    let names = moved.into_iter().flat_map(Move::names);
    let alone = alone_with(files.iter().map(|(found, _)| found).chain(names));
    let mut places = Vec::new();
    let mut moving = None;
    let mut ready = || {
        for (found, text) in files {
            places.push(Place::prepare(found, text)?);
        }
        moving = moved
            .map(|moved| Moving::prepare(moved, files))
            .transpose()?;
        before(Step::Check);
        let is_over = lock(is_over);
        if *is_over {
            return Err(SaveError::Failed("the call was stopped".into()));
        }
        for place in &places {
            place.check()?;
        }
        if let Some(moving) = &moving {
            moving.check()?;
        }
        before(Step::Rename);
        Ok(is_over)
    };
    let ready = ready();
    let saved = match &ready {
        Ok(_not_over) => put_all(&mut places, moving.as_mut()),
        Err(why) => Err(why.clone()),
    };
    for place in places.iter().filter(|place| place.is_written) {
        progress.wrote(&place.found.path);
    }
    if let Some(moving) = moving.as_ref().filter(|moving| moving.is_done) {
        for name in moving.what.names() {
            progress.wrote(&name.path);
        }
    }
    drop(ready);
    if let Err(why) = saved {
        let left = places.iter().filter_map(|place| place.left.clone());
        let left: Vec<_> = left.chain(moving.and_then(|moving| moving.left)).collect();
        return Err(match (why, left.is_empty()) {
            (SaveError::Failed(why), true) => {
                SaveError::Failed(format!("{why}; nothing was written"))
            }
            (SaveError::Failed(why), false) => {
                SaveError::Failed(format!("{why}; {}", left.join("; ")))
            }
            (changed, true) => changed,
            (SaveError::Changed(shown), false) => SaveError::Failed(format!(
                "{shown}: it changed while you were editing; {}",
                left.join("; ")
            )),
        });
    }
    let linked = places.iter().filter(|place| place.leaves_other_names());
    let mut notes: Vec<_> = linked
        .map(|place| {
            let shown = &place.found.shown;
            format!("Warning: {shown} has other names (hard links), and they keep the old text.")
        })
        .collect();
    // The old files go before anything else takes time.
    drop(places);
    drop(alone);
    let until = Instant::now() + SYNTAX_TIME;
    notes.extend(files.iter().flat_map(|(found, text)| {
        let before = found.text().unwrap_or_default();
        let shown = &found.shown;
        let generated = is_generated(before).then(|| {
            format!("Warning: {shown} says that it is generated. The next run of its generator can undo this edit.")
        });
        let broken = newly_broken(found, text, until).map(|line| {
            format!("Warning: {shown} had no syntax error before this edit and has one now, near line {line}.")
        });
        [generated, broken].into_iter().flatten()
    }));
    Ok(notes)
}

/// Puts all new texts in their places and moves the file, or puts back what was there.
fn put_all(places: &mut [Place<'_>], moving: Option<&mut Moving<'_>>) -> Result<(), SaveError> {
    let mut done = 0;
    let put = places.iter_mut().try_for_each(|place| {
        place.put()?;
        done += 1;
        Ok(())
    });
    let put = put.and_then(|()| moving.map_or(Ok(()), Moving::put));
    if put.is_err() {
        for place in places[..done].iter_mut().rev() {
            place.put_back();
        }
    }
    put
}

/// The line of the first syntax error of a file that had none.
fn newly_broken(found: &Found, text: &str, until: Instant) -> Option<usize> {
    let lang = Lang::from_extension(found.path.extension()?.to_str()?)?;
    let error_in = |text| {
        syntax_error(lang, text, || match Instant::now() < until {
            true => Ok(()),
            false => Err("it takes too long".into()),
        })
    };
    let before = found.bytes.as_ref().and_then(|_| found.text().ok())?;
    if error_in(before) != Ok(None) {
        return None;
    }
    error_in(text).ok()?
}

/// Always takes the locks in the same order, so that two saves cannot wait for each other.
fn alone_with<'a>(files: impl Iterator<Item = &'a Found>) -> Vec<MutexGuard<'static, ()>> {
    let number = |found: &Found| {
        let mut hasher = DefaultHasher::new();
        found.path.hash(&mut hasher);
        hasher.finish() as usize % LOCKS.len()
    };
    let mut numbers: Vec<_> = files.map(number).collect();
    numbers.sort_unstable();
    numbers.dedup();
    numbers.into_iter().map(|n| lock(&LOCKS[n])).collect()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One file on its way to the disk.
struct Place<'a> {
    found: &'a Found,
    text: &'a str,
    folder: Folder,
    name: &'a OsStr,
    /// The file beside the target: first the new one, and the old one after they have
    /// changed places. `None` when the target is written in place. It goes with this.
    beside: Option<OsString>,
    /// What the file allows, and whether it has other names.
    permissions: Option<Permissions>,
    has_other_names: bool,
    is_written: bool,
    /// What the model has to know when this file could not be put back.
    left: Option<String>,
}

impl<'a> Place<'a> {
    fn prepare(found: &'a Found, text: &'a str) -> Result<Self, SaveError> {
        let failed = |error| failed(found, error);
        let (Some(above), Some(name)) = (found.path.parent(), found.path.file_name()) else {
            return Err(failed(io::ErrorKind::IsADirectory.into()));
        };
        let is_new = found.bytes.is_none();
        let folder = Folder::open(above, is_new).map_err(|error| match is_new {
            true => SaveError::Failed(format!(
                "could not create parent directory {}: {error}",
                above.display()
            )),
            false => failed(error),
        })?;
        folder.remove_leftovers();
        let mut place = Self {
            found,
            text,
            folder,
            name,
            beside: None,
            permissions: None,
            has_other_names: false,
            is_written: false,
            left: None,
        };
        if is_new {
            let beside = place.folder.write_beside(text.as_bytes(), None);
            place.beside = Some(beside.map_err(failed)?);
            return Ok(place);
        }
        let old = place.folder.open_file(name, true).map_err(|error| {
            match error.kind() == io::ErrorKind::PermissionDenied {
                true => failed(io::Error::other("it is read-only")),
                false => failed(error),
            }
        })?;
        let meta = old.metadata().map_err(failed)?;
        // This also holds for root, whom the system would let through.
        if meta.permissions().readonly() {
            return Err(failed(io::Error::other("it is read-only")));
        }
        place.has_other_names = folder::names_of(&meta) > 1;
        place.permissions = Some(meta.permissions());
        place.beside = match place.folder.write_beside(text.as_bytes(), Some(&old)) {
            Ok(beside) => Some(beside),
            Err(error) if only_in_place(&error) => None,
            Err(error) => return Err(failed(error)),
        };
        Ok(place)
    }

    /// Fails when the file, or the way to it, is no longer what the tool found.
    fn check(&self) -> Result<(), SaveError> {
        match self.is_as_found(self.name) {
            Ok(true) if self.folder.is_in_place() => Ok(()),
            Ok(_) => Err(SaveError::Changed(self.found.shown.clone())),
            Err(error) => Err(failed(self.found, error)),
        }
    }

    /// Whether the file with this `name` in the folder is the one that the tool found.
    fn is_as_found(&self, name: &OsStr) -> io::Result<bool> {
        let mut file = match self.folder.open_file(name, false) {
            Err(error) if is_gone(&error) => return Ok(self.found.bytes.is_none()),
            file => file?,
        };
        let Some(before) = &self.found.bytes else {
            return Ok(false);
        };
        let is_allowed_the_same = Some(file.metadata()?.permissions()) == self.permissions;
        Ok(is_allowed_the_same && holds(&mut file, before)?)
    }

    fn put(&mut self) -> Result<(), SaveError> {
        let Some(beside) = &self.beside else {
            return self.put_in_place();
        };
        if self.found.bytes.is_none() {
            match self.folder.give(beside, &self.folder, self.name) {
                Ok(()) => self.beside = None,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    return Err(SaveError::Changed(self.found.shown.clone()));
                }
                Err(error) => return Err(failed(self.found, error)),
            }
        } else {
            match self.folder.swap(beside, self.name) {
                Ok(old) => self.beside = Some(old),
                Err(error) if only_in_place(&error) => return self.put_in_place(),
                Err(error) => return Err(failed(self.found, error)),
            }
        }
        self.is_written = true;
        let old = self.beside.as_deref();
        let was_as_found = old.is_none_or(|old| self.is_as_found(old).unwrap_or(false));
        if was_as_found && self.folder.is_in_place() {
            return Ok(());
        }
        self.put_back();
        Err(SaveError::Changed(self.found.shown.clone()))
    }

    fn put_in_place(&mut self) -> Result<(), SaveError> {
        self.remove_beside();
        // Here the old file cannot be compared afterwards.
        self.check()?;
        let before = self.found.bytes.as_deref().unwrap_or_default();
        self.is_written = true;
        self.overwrite(before, self.text.as_bytes())
            .map_err(|error| {
                self.is_written = self.left.is_some();
                failed(self.found, error)
            })
    }

    /// Writes `new` over the target, or `old` again when that fails.
    fn overwrite(&mut self, old: &[u8], new: &[u8]) -> io::Result<()> {
        let copy = copy_of(old).map_err(|error| {
            io::Error::other(format!(
                "the temporary folder takes no copy of the old text: {error}"
            ))
        })?;
        let mut file = self.folder.open_file(self.name, true)?;
        let written = fill(&mut file, new);
        if written.is_err() && fill(&mut file, old).is_err() {
            let old = keep(copy)?;
            self.left = Some(format!(
                "{} may hold a part of the new text; its old text is in {}",
                self.found.shown,
                old.display()
            ));
        }
        written
    }

    /// Takes the save back, unless somebody else has changed the file since.
    fn put_back(&mut self) {
        let back = match (self.beside.take(), &self.found.bytes) {
            (Some(old), _) => self.swap_back(old),
            (None, Some(before)) => self
                .is_as_written(self.name)
                .and_then(|()| self.overwrite(self.text.as_bytes(), before)),
            (None, None) => self
                .is_as_written(self.name)
                .and_then(|()| self.folder.remove(self.name)),
        };
        self.is_written = back.is_err();
        if let Err(error) = back {
            let mut left = format!("{} could not be put back: {error}", self.found.shown);
            if let Some(before) = &self.found.bytes {
                // Rather not beside the target, where it is removed one day.
                let copy = copy_of(before).and_then(keep).ok();
                let old =
                    copy.or_else(|| Some(self.found.path.with_file_name(self.beside.take()?)));
                if let Some(old) = old {
                    left += &format!("; its old text is in {}", old.display());
                }
            }
            self.left = Some(left);
        }
    }

    /// Exchanges the target with the file `old`, and once more when the one that comes out
    /// is not what this save wrote.
    fn swap_back(&mut self, old: OsString) -> io::Result<()> {
        let new = match self.folder.swap(&old, self.name) {
            Ok(new) => new,
            Err(error) => {
                self.beside = Some(old);
                return Err(error);
            }
        };
        let is_ours = self.is_as_written(&new);
        if is_ours.is_ok() {
            self.beside = Some(new);
            return is_ours;
        }
        match self.folder.swap(&new, self.name) {
            Ok(old) => self.beside = Some(old),
            // Then their text stays beside the target.
            Err(error) => {
                let theirs = self.found.path.with_file_name(new);
                return Err(io::Error::other(format!(
                    "somebody else has changed it, their text is in {}: {error}",
                    theirs.display()
                )));
            }
        }
        is_ours
    }

    /// Fails unless the file with this `name` in the folder holds what this save wrote.
    fn is_as_written(&self, name: &OsStr) -> io::Result<()> {
        let mut file = self.folder.open_file(name, false)?;
        match holds(&mut file, self.text.as_bytes())? {
            true => Ok(()),
            false => Err(io::Error::other("somebody else has changed it meanwhile")),
        }
    }

    fn leaves_other_names(&self) -> bool {
        self.has_other_names && self.beside.is_some()
    }

    fn remove_beside(&mut self) {
        if let Some(beside) = self.beside.take() {
            if let Err(error) = self.folder.remove(&beside) {
                tracing::warn!(%error, "a file of a save stays in the project for now");
            }
        }
    }
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.remove_beside();
    }
}

/// Whether the file is a regular one with these bytes.
fn holds(file: &mut File, bytes: &[u8]) -> io::Result<bool> {
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() != bytes.len() as u64 {
        return Ok(false);
    }
    let mut now = Vec::with_capacity(bytes.len());
    file.read_to_end(&mut now)?;
    Ok(now == bytes)
}

fn failed(found: &Found, error: io::Error) -> SaveError {
    match is_gone(&error) {
        true => SaveError::Changed(found.shown.clone()),
        false => SaveError::Failed(format!("write {}: {error}", found.shown)),
    }
}

/// Whether the system allows no other file in the place of the target.
fn only_in_place(error: &io::Error) -> bool {
    use io::ErrorKind::{CrossesDevices, PermissionDenied, ResourceBusy, Unsupported};
    matches!(
        error.kind(),
        PermissionDenied | Unsupported | ResourceBusy | CrossesDevices
    )
}

fn copy_of(text: &[u8]) -> io::Result<tempfile::NamedTempFile> {
    let mut copy = tempfile::Builder::new().prefix("ocean-save-").tempfile()?;
    copy.write_all(text)?;
    folder::sync(copy.as_file())?;
    Ok(copy)
}

fn keep(copy: tempfile::NamedTempFile) -> io::Result<PathBuf> {
    Ok(copy.into_temp_path().keep()?)
}

fn fill(file: &mut File, bytes: &[u8]) -> io::Result<()> {
    file.rewind()?;
    file.write_all(bytes)?;
    file.set_len(bytes.len() as u64)?;
    folder::sync(file)
}
