//! A file that gets another name in the call that changes the files which name it.

use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use super::folder::Folder;
use super::{failed, holds, in_background, is_gone, Found, SaveError};
use crate::private_files::resolve_lossy;

/// A file and the name that it gets.
#[derive(Debug, Clone)]
pub struct Move {
    from: Found,
    /// Nothing is there yet.
    to: Found,
    /// The disk takes both names for the same one, because it ignores case.
    is_respelled: bool,
}

impl Move {
    /// Finds the file and checks that its new name is free.
    pub async fn new(from: &Path, to: &Path) -> Result<Self, SaveError> {
        let shown = |path: &Path| path.display().to_string();
        let refused = |path, why| SaveError::Failed(format!("{}: {why}", shown(path)));
        // A link would stay, and lead nowhere then.
        let is_link = tokio::fs::symlink_metadata(from).await;
        if is_link.is_ok_and(|meta| meta.is_symlink()) {
            return Err(refused(from, io::Error::other("it is a link")));
        }
        let found = Found::at(from, shown(from)).await;
        let from = found.map_err(|error| refused(from, error))?;
        let (old, new) = (from.path.clone(), to.to_owned());
        let free = in_background(move || free_name(&old, &new)).await;
        let free = free.and_then(|free| free);
        let (path, is_respelled) = free.map_err(|error| refused(to, error))?;
        let to = Found {
            shown: shown(to),
            path,
            bytes: None,
        };
        Ok(Self {
            from,
            to,
            is_respelled,
        })
    }

    /// Where the file is, and where it will be, all links followed.
    pub fn paths(&self) -> [&Path; 2] {
        self.names().map(|name| &*name.path)
    }

    pub(super) fn names(&self) -> [&Found; 2] {
        [&self.from, &self.to]
    }
}

/// `to` with the links before its last part followed, and whether that is only another
/// spelling of `from`. Fails when anything else has this name.
fn free_name(from: &Path, to: &Path) -> io::Result<(PathBuf, bool)> {
    let to = std::path::absolute(to)?;
    let (Some(folder), Some(name)) = (to.parent(), to.file_name()) else {
        return Err(ErrorKind::InvalidInput.into());
    };
    let real = folder.canonicalize();
    let real = real.unwrap_or_else(|_| resolve_lossy(folder, |_| {}));
    let path = real.join(name);
    let there = match path.symlink_metadata() {
        Err(error) if is_gone(&error) => return Ok((path, false)),
        there => there?,
    };
    let is_same_file = !there.is_symlink() && path.canonicalize()? == from;
    match is_same_file && path != from {
        true => Ok((path, true)),
        false => Err(io::Error::other("there is a file with this name")),
    }
}

/// A [`Move`] on its way.
pub(super) struct Moving<'a> {
    pub(super) what: &'a Move,
    /// What the file holds when it is moved.
    text: &'a [u8],
    folders: [Folder; 2],
    names: [&'a OsStr; 2],
    pub(super) is_done: bool,
    /// What the model has to know when the file could not be moved back.
    pub(super) left: Option<String>,
}

impl<'a> Moving<'a> {
    pub(super) fn prepare(what: &'a Move, files: &'a [(Found, String)]) -> Result<Self, SaveError> {
        let place = |found: &'a Found, create| {
            let (above, name) = (found.path.parent(), found.path.file_name());
            let (above, name) = above.zip(name).ok_or(ErrorKind::IsADirectory)?;
            io::Result::Ok((Folder::open(above, create)?, name))
        };
        let (old, from) = place(&what.from, false).map_err(|e| failed(&what.from, e))?;
        let (new, to) = place(&what.to, true).map_err(|e| failed(&what.to, e))?;
        let edited = files.iter().find(|(file, _)| file.path == what.from.path);
        let text = match edited {
            Some((_, text)) => text.as_bytes(),
            None => what.from.bytes.as_deref().unwrap_or_default(),
        };
        Ok(Self {
            what,
            text,
            folders: [old, new],
            names: [from, to],
            is_done: false,
            left: None,
        })
    }

    /// Fails when the file is no longer what the tool found, before anything is saved.
    pub(super) fn check(&self) -> Result<(), SaveError> {
        let before = self.what.from.bytes.as_deref().unwrap_or_default();
        self.is_at(0, before)
    }

    /// Whether the file has its old (0) or new (1) name and holds `bytes`.
    fn is_at(&self, place: usize, bytes: &[u8]) -> Result<(), SaveError> {
        let from = &self.what.from;
        let file = self.folders[place].open_file(self.names[place], false);
        let is_the_same = file.and_then(|mut file| holds(&mut file, bytes));
        match is_the_same.map_err(|error| failed(from, error))? {
            true if self.folders.iter().all(Folder::is_in_place) => Ok(()),
            _ => Err(SaveError::Changed(from.shown.clone())),
        }
    }

    pub(super) fn put(&mut self) -> Result<(), SaveError> {
        self.rename(0, 1)
            .map_err(|error| match error.kind() == ErrorKind::AlreadyExists {
                true => SaveError::Changed(self.what.to.shown.clone()),
                false => failed(&self.what.from, error),
            })?;
        self.is_done = true;
        let moved = self.is_at(1, self.text);
        if moved.is_err() {
            match self.rename(1, 0) {
                Ok(()) => self.is_done = false,
                Err(error) => {
                    let [from, to] = self.what.names().map(|name| &name.shown);
                    self.left = Some(format!("{from} could not be moved back from {to}: {error}"));
                }
            }
        }
        moved
    }

    fn rename(&self, from: usize, to: usize) -> io::Result<()> {
        let (folder, new) = (&self.folders[to], self.names[to]);
        match self.what.is_respelled {
            true => self.folders[from].rename(self.names[from], folder, new),
            false => self.folders[from].give(self.names[from], folder, new),
        }
    }
}
