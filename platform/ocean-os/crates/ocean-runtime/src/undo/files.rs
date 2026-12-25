//! Reads and writes files of a project without ever going through a link.

#[cfg(not(unix))]
pub(super) use other::{is_unchanged, replace};
#[cfg(unix)]
pub(super) use unix::{is_unchanged, replace};

#[cfg(unix)]
mod unix {
    use std::fs::File;
    use std::io::{Error, ErrorKind, Read, Result};
    use std::os::fd::OwnedFd;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use rustix::fs::{
        chmodat, mkdirat, open, openat, readlinkat, renameat, statat, unlinkat, AtFlags, FileType,
        Mode, OFlags,
    };
    use rustix::io::Errno;

    use super::super::plan::Step;

    const FOLDER: OFlags = OFlags::DIRECTORY
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);
    /// A pipe that took the place of a file must not hold the undo up.
    const FILE: OFlags = OFlags::NOFOLLOW
        .union(OFlags::NONBLOCK)
        .union(OFlags::CLOEXEC);

    /// Whether the file of `step` is still what the plan was made for. `seen` is a
    /// copy of that.
    pub(in super::super) fn is_unchanged(root: &Path, step: &Step, seen: &Path) -> bool {
        let top = open(root, FOLDER, Mode::empty()).map_err(Error::from);
        top.and_then(|top| check(&top, step, seen)).unwrap_or(false)
    }

    /// Puts the files that wait in the folder `new` in their places and deletes
    /// the others. `seen` and `new` hold them under the numbers of their steps.
    /// Returns the steps that failed.
    pub(in super::super) fn replace(
        root: &Path,
        steps: &[Step],
        seen: &Path,
        new: &Path,
    ) -> Result<Vec<(usize, Error)>> {
        let top = open(root, FOLDER, Mode::empty())?;
        let new = open(new, FOLDER, Mode::empty())?;
        // Files come back before others go. When Ocean is stopped in between, there
        // is one too many and not one too few.
        let mut order: Vec<_> = steps.iter().enumerate().collect();
        order.sort_by_key(|(_, step)| (step.after_deletions, step.then.is_none()));
        let mut failed = Vec::new();
        for (n, step) in order {
            let number = n.to_string();
            let done = check(&top, step, &seen.join(&number)).and_then(|same| match same {
                true if step.then.is_some() => put(&top, step, &new, &number),
                true => delete(&top, &step.path),
                false => Err(Error::other("it was changed at the same moment")),
            });
            failed.extend(done.err().map(|error| (n, error)));
        }
        Ok(failed)
    }

    fn check(top: &OwnedFd, step: &Step, seen: &Path) -> Result<bool> {
        let (folders, name) = split(&step.path);
        let folder = match walk(top, folders, false) {
            Err(error) if error.kind() == ErrorKind::NotADirectory => {
                return Ok(step.now.is_none() && step.after_deletions);
            }
            folder => folder?,
        };
        let Some(folder) = folder else {
            return Ok(step.now.is_none());
        };
        let meta = match statat(&folder, name, AtFlags::SYMLINK_NOFOLLOW) {
            Err(Errno::NOENT) => return Ok(step.now.is_none()),
            meta => meta?,
        };
        let kind = FileType::from_raw_mode(meta.st_mode);
        let Some(now) = &step.now else {
            return Ok(kind == FileType::Directory && step.after_deletions);
        };
        if now.is_link() {
            let target = seen.read_link()?;
            return Ok(kind == FileType::Symlink
                && readlinkat(&folder, name, Vec::new())?.as_bytes()
                    == target.as_os_str().as_bytes());
        }
        let runs = Mode::from_raw_mode(meta.st_mode).contains(Mode::XUSR);
        if kind != FileType::RegularFile || runs != (now.mode == "100755") {
            return Ok(false);
        }
        let mut bytes = Vec::new();
        File::from(openat(&folder, name, FILE, Mode::empty())?).read_to_end(&mut bytes)?;
        Ok(bytes == std::fs::read(seen)?)
    }

    fn put(top: &OwnedFd, step: &Step, new: &OwnedFd, number: &str) -> Result<()> {
        let (folders, name) = split(&step.path);
        let folder = walk(top, folders, true)?.ok_or(ErrorKind::NotFound)?;
        if let (Some(now), Some(then)) = (&step.now, &step.then) {
            if !now.is_link() && !then.is_link() {
                // Git knows only whether a file can be run. The rest stays as it is.
                let meta = statat(&folder, name, AtFlags::SYMLINK_NOFOLLOW)?;
                let mut mode = Mode::from_raw_mode(meta.st_mode);
                if now.mode != then.mode {
                    let all = Mode::XUSR | Mode::XGRP | Mode::XOTH;
                    let readers = Mode::from_raw_mode((mode.as_raw_mode() & 0o444) >> 2);
                    mode = mode.difference(all);
                    if then.mode == "100755" {
                        mode |= readers;
                    }
                }
                chmodat(new, number, mode, AtFlags::empty())?;
            }
        }
        Ok(renameat(new, number, &folder, name)?)
    }

    /// Deletes a file, and the folders that are empty without it, as Git does.
    fn delete(top: &OwnedFd, path: &str) -> Result<()> {
        let (mut folders, name) = split(path);
        let folder = walk(top, folders, false)?.ok_or(ErrorKind::NotFound)?;
        unlinkat(&folder, name, AtFlags::empty())?;
        while !folders.is_empty() {
            let (above, name) = split(folders);
            let removed = walk(top, above, false)?
                .is_some_and(|folder| unlinkat(&folder, name, AtFlags::REMOVEDIR).is_ok());
            if !removed {
                break;
            }
            folders = above;
        }
        Ok(())
    }

    fn split(path: &str) -> (&str, &str) {
        path.rsplit_once('/').unwrap_or(("", path))
    }

    /// Opens `folders` below `top` one after the other. `None` when one is missing.
    /// `NotADirectory` when a file or a link is in the place of one.
    fn walk(top: &OwnedFd, folders: &str, create: bool) -> Result<Option<OwnedFd>> {
        let mut folder = top.try_clone()?;
        for name in folders.split('/').filter(|name| !name.is_empty()) {
            if name == ".." {
                return Err(ErrorKind::InvalidInput.into());
            }
            if create {
                match mkdirat(&folder, name, Mode::from_raw_mode(0o777)) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            folder = match openat(&folder, name, FOLDER, Mode::empty()) {
                Ok(next) => next,
                Err(Errno::NOENT) => return Ok(None),
                Err(error) => {
                    let meta = statat(&folder, name, AtFlags::SYMLINK_NOFOLLOW)?;
                    return Err(match FileType::from_raw_mode(meta.st_mode) {
                        FileType::Directory => error.into(),
                        _ => ErrorKind::NotADirectory.into(),
                    });
                }
            };
        }
        Ok(Some(folder))
    }
}

/// `UndoStore::open` refuses, so nothing gets here.
#[cfg(not(unix))]
mod other {
    use std::io::{Error, ErrorKind, Result};
    use std::path::Path;

    use super::super::plan::Step;

    pub(in super::super) fn is_unchanged(_: &Path, _: &Step, _: &Path) -> bool {
        false
    }

    pub(in super::super) fn replace(
        _: &Path,
        _: &[Step],
        _: &Path,
        _: &Path,
    ) -> Result<Vec<(usize, Error)>> {
        Err(ErrorKind::Unsupported.into())
    }
}
