//! What a tab knows about its file on disk, and how it writes to that file without
//! losing what somebody else wrote there meanwhile.

use std::{
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    time::SystemTime,
};

use sha2::{Digest as _, Sha256};

use super::EditorTab;
use crate::shell::{
    app::card::Attention,
    diff::{changed_rows, DiffRow},
    highlight::Highlighter,
};

/// As many links as an operating system follows, one after the other.
const LINKS: usize = 40;

type Stamp = Option<(u64, Option<SystemTime>)>;

/// The file as the tab last read or wrote it.
#[derive(Debug, Clone, Default)]
pub(super) struct OnDisk {
    /// Size and time. While they stay, the file is not read again.
    stamp: Stamp,
    /// Of its text. None: there was no file.
    hash: Option<[u8; 32]>,
}

/// The tab has changes of its own, and the file is not the one that it knew.
pub struct Conflict {
    found: OnDisk,
    theirs: String,
    /// What saving would change in the file, while the person looks at it.
    pub both: Option<Vec<DiffRow>>,
    pub scroll: usize,
    pub(in crate::shell) attention: Attention,
}

impl Conflict {
    /// Somebody removed the file.
    pub fn gone(&self) -> bool {
        self.found.hash.is_none()
    }
}

enum Written {
    Yes(OnDisk),
    /// Nothing was written, because this stands there.
    Not(Conflict),
}

impl EditorTab {
    /// Write the text to its file. If somebody else changed the file, nothing is
    /// written and `conflict` asks what to do. If it fails, `problem` says why.
    pub fn save(&mut self) {
        self.conflict = None;
        self.problem = None;
        match write(&self.path, &self.text(), &self.on_disk) {
            Ok(Written::Yes(on_disk)) => {
                self.on_disk = on_disk;
                self.dirty = false;
            }
            Ok(Written::Not(conflict)) => self.conflict = Some(conflict),
            Err(error) => self.problem = Some(format!("Not saved: {error}")),
        }
    }

    /// Write over the text that the question was about, and over no later one.
    pub fn keep_mine(&mut self) {
        if let Some(conflict) = self.conflict.take() {
            self.on_disk = conflict.found;
            self.save();
        }
    }

    /// Take the text of the file and drop the changes made here.
    pub fn reload(&mut self, hl: &Highlighter) {
        self.conflict = None;
        self.on_disk.stamp = stamp(&self.path);
        self.problem = match read_text(&self.path) {
            Ok((Some(text), found)) => {
                if self.dirty || found.hash != self.on_disk.hash {
                    self.set_text(&text, hl);
                }
                self.on_disk = found;
                self.dirty = false;
                None
            }
            Ok((None, _)) => Some("This file is gone from the disk.".into()),
            Err(error) => Some(format!("Not reloaded: {error}")),
        };
    }

    /// Reload a file that changed, unless the tab has changes of its own. Returns
    /// whether it did.
    pub fn follow_disk(&mut self, hl: &Highlighter) -> bool {
        let changed = !self.dirty && !self.image_preview && stamp(&self.path) != self.on_disk.stamp;
        if changed {
            self.reload(hl);
        }
        changed
    }

    pub fn show_both(&mut self) {
        let mine = self.text();
        if let Some(conflict) = &mut self.conflict {
            conflict.scroll = 0;
            conflict.both = match conflict.both {
                Some(_) => None,
                None => Some(changed_rows(&conflict.theirs, &mine)),
            };
        }
    }
}

/// The text of the file, or None without a file.
pub(super) fn read_text(path: &Path) -> io::Result<(Option<String>, OnDisk)> {
    let (bytes, on_disk) = read(path)?;
    let text = bytes.map(String::from_utf8).transpose();
    let text = text.map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "it is not text"))?;
    Ok((text, on_disk))
}

/// The stamp is older than the bytes, so that the next look finds a change that
/// came between them.
fn read(path: &Path) -> io::Result<(Option<Vec<u8>>, OnDisk)> {
    let stamp = stamp(path);
    let bytes = match fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let hash = bytes.as_deref().map(hash);
    Ok((bytes, OnDisk { stamp, hash }))
}

fn write(path: &Path, text: &str, known: &OnDisk) -> io::Result<Written> {
    let file = behind_links(path)?;
    let new = beside(&file, text)?;
    let mine = Some(hash(text.as_bytes()));
    // Look last, so that hardly any time is left for a change that nobody sees.
    let (theirs, found) = read(&file)?;
    if found.hash == mine {
        return Ok(Written::Yes(found));
    }
    if found.hash != known.hash {
        return Ok(Written::Not(Conflict {
            found,
            theirs: String::from_utf8_lossy(&theirs.unwrap_or_default()).into_owned(),
            both: None,
            scroll: 0,
            attention: Attention::new(),
        }));
    }
    let stamp = match new {
        Some(new) => {
            let stamp = stamp_of(&new.as_file().metadata()?);
            match new.persist(&file) {
                Ok(_) => stamp,
                Err(refused) if takes_no_new_file(&refused.error) => in_place(&file, text)?,
                Err(error) => return Err(error.error),
            }
        }
        None => in_place(&file, text)?,
    };
    Ok(Written::Yes(OnDisk { stamp, hash: mine }))
}

/// A file with `text` and the mode of `file` that can take its place. None: only
/// `file` itself can be written, or keeps its owner and its other names.
fn beside(file: &Path, text: &str) -> io::Result<Option<tempfile::NamedTempFile>> {
    // A rename would also replace a file that this person may not write.
    let old = match fs::OpenOptions::new().write(true).open(file) {
        Ok(old) => Some(old.metadata()?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let mut builder = tempfile::Builder::new();
    builder.prefix(".ocean-save-");
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666));
    let folder = file.parent().filter(|folder| *folder != Path::new(""));
    let mut new = match builder.tempfile_in(folder.unwrap_or(Path::new("."))) {
        Err(error) if old.is_some() && takes_no_new_file(&error) => return Ok(None),
        new => new?,
    };
    // Also when it is not used: a full disk has to show before `file` is emptied.
    new.write_all(text.as_bytes())?;
    new.as_file().sync_all()?;
    if let Some(old) = old {
        if !replaceable(&old, &new.as_file().metadata()?) || !takes_labels(file, new.as_file())? {
            return Ok(None);
        }
        new.as_file().set_permissions(old.permissions())?;
    }
    Ok(Some(new))
}

/// The folder refuses a new file or a rename, whatever is in it. A full disk is
/// not such a case: writing in place would lose the old text there.
fn takes_no_new_file(error: &io::Error) -> bool {
    use io::ErrorKind::{CrossesDevices, PermissionDenied, ReadOnlyFilesystem, ResourceBusy};
    matches!(
        error.kind(),
        PermissionDenied | ReadOnlyFilesystem | ResourceBusy | CrossesDevices
    )
}

/// Whether nothing but the text differs once `new` has the name of `old`.
#[cfg(unix)]
fn replaceable(old: &fs::Metadata, new: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    old.nlink() == 1 && (old.uid(), old.gid()) == (new.uid(), new.gid())
}

#[cfg(not(unix))]
fn replaceable(_old: &fs::Metadata, _new: &fs::Metadata) -> bool {
    true
}

/// Whether `new` has the access list, the tags and other labels of the file at `old`.
#[cfg(target_os = "macos")]
fn takes_labels(old: &Path, new: &fs::File) -> io::Result<bool> {
    use std::os::fd::AsRawFd as _;
    let old = fs::File::open(old)?;
    let labels = libc::COPYFILE_ACL | libc::COPYFILE_XATTR;
    // SAFETY: both files stay open during the call, which needs no state.
    let result = unsafe {
        libc::fcopyfile(
            old.as_raw_fd(),
            new.as_raw_fd(),
            std::ptr::null_mut(),
            labels,
        )
    };
    Ok(result == 0)
}

/// Whether `new` has the access list and other labels of the file at `old`. The system
/// puts some on every new file, such as those that the folder hands down.
#[cfg(target_os = "linux")]
fn takes_labels(old: &Path, new: &fs::File) -> io::Result<bool> {
    use std::{collections::BTreeMap, ffi::CString, os::fd::AsRawFd as _};
    /// More than the system lets a file have, of names and of one value.
    const MOST: usize = 64 * 1024;
    let read = |call: &dyn Fn(*mut libc::c_void, usize) -> isize| {
        let mut bytes = vec![0u8; MOST];
        let length = call(bytes.as_mut_ptr().cast(), bytes.len());
        // A file system without labels refuses the question.
        bytes.truncate(usize::try_from(length).unwrap_or(0));
        bytes
    };
    let labels = |file: &fs::File| -> BTreeMap<CString, Vec<u8>> {
        let file = file.as_raw_fd();
        // SAFETY: the buffer is as long as the call is told.
        let names = read(&|bytes, length| unsafe { libc::flistxattr(file, bytes.cast(), length) });
        let names = names
            .split(|byte| *byte == 0)
            .filter(|name| !name.is_empty());
        let labels = names.filter_map(|name| {
            let name = CString::new(name).ok()?;
            // SAFETY: the same, and the name ends with a zero.
            let value = read(&|bytes, length| unsafe {
                libc::fgetxattr(file, name.as_ptr(), bytes, length)
            });
            Some((name, value))
        });
        labels.collect()
    };
    Ok(labels(&fs::File::open(old)?) == labels(new))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn takes_labels(_old: &Path, _new: &fs::File) -> io::Result<bool> {
    Ok(true)
}

fn in_place(file: &Path, text: &str) -> io::Result<Stamp> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(file)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    Ok(stamp_of(&file.metadata()?))
}

/// The file that a link leads to, which does not have to be there yet.
fn behind_links(path: &Path) -> io::Result<PathBuf> {
    let mut path = path.to_path_buf();
    for _ in 0..LINKS {
        match fs::read_link(&path) {
            Ok(next) => path = path.parent().unwrap_or(Path::new("")).join(next),
            Err(_) => return Ok(path),
        }
    }
    Err(io::Error::other("its link leads nowhere"))
}

fn stamp(path: &Path) -> Stamp {
    stamp_of(&fs::metadata(path).ok()?)
}

fn stamp_of(file: &fs::Metadata) -> Stamp {
    Some((file.len(), file.modified().ok()))
}

fn hash(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

#[cfg(test)]
mod tests;
