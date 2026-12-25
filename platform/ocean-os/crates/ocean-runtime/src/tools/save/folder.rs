//! A folder that stays the same one when its name is given to a link meanwhile.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use uuid::Uuid;

#[cfg(not(unix))]
use other as system;
#[cfg(unix)]
use unix as system;

pub(super) use system::{names_of, Folder};

/// The name of a file beside a target is this, when it was made in seconds since 1970,
/// `-` and a number that nobody else has.
const PREFIX: &str = ".ocean-save-";
/// No save takes this long. A file that is older was left by a process that ended.
const LEFT_BEHIND: Duration = Duration::from_secs(10 * 60);

fn since_1970() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

fn new_name() -> OsString {
    let made = since_1970().as_secs();
    format!("{PREFIX}{made}-{}", Uuid::new_v4().simple()).into()
}

/// Whether a file with this name belongs to a save and not to the project.
pub(crate) fn is_unfinished(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(PREFIX.as_bytes())
}

fn is_left_behind(name: &OsStr) -> bool {
    let made = name
        .to_str()
        .and_then(|name| name.strip_prefix(PREFIX)?.split('-').next()?.parse().ok());
    made.is_some_and(|made| Duration::from_secs(made) + LEFT_BEHIND < since_1970())
}

/// Removes a file of a save that a crash has ended.
pub(crate) fn remove_if_left_behind(path: &Path) {
    if path.file_name().is_some_and(is_left_behind) {
        if let Err(error) = std::fs::remove_file(path) {
            tracing::warn!(%error, "a file that a save left behind cannot be removed");
        }
    }
}

/// Whether nothing is there any more, or a link or a file where a folder was.
pub(super) fn is_gone(error: &Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// Waits until the file is on the disk. A disk that cannot say so, often one of another
/// machine, must not keep the file from being saved.
pub(super) fn sync(file: &File) -> Result<()> {
    let synced = file.sync_all();
    #[cfg(target_vendor = "apple")]
    let synced = synced.or_else(|_| rustix::fs::fsync(file).map_err(Error::from));
    match synced {
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::Unsupported | ErrorKind::InvalidInput
            ) =>
        {
            Ok(())
        }
        synced => synced,
    }
}

impl Folder {
    /// Writes a new file and returns its name. It gets the owner, the rights and the
    /// attributes of the file `like`.
    pub(super) fn write_beside(&self, bytes: &[u8], like: Option<&File>) -> Result<OsString> {
        let name = new_name();
        let mut file = self.create(&name, like.is_some())?;
        let written = file
            .write_all(bytes)
            .and_then(|()| like.map_or(Ok(()), |like| system::copy_attributes(like, &file)))
            .and_then(|()| sync(&file));
        drop(file);
        if let Err(error) = written {
            let _ = self.remove(&name);
            return Err(error);
        }
        Ok(name)
    }

    /// Puts the file `new` in the place of `name`. Returns the name that the old file
    /// has then.
    pub(super) fn swap(&self, new: &OsStr, name: &OsStr) -> Result<OsString> {
        match self.exchange(new, name) {
            Ok(()) => Ok(new.to_owned()),
            Err(_) => self.replace(new, name),
        }
    }

    /// [`swap`](Self::swap) where the disk cannot exchange two files.
    pub(super) fn replace(&self, new: &OsStr, name: &OsStr) -> Result<OsString> {
        let old = new_name();
        let old = match self.link(name, &old) {
            Ok(()) => old,
            Err(_) => {
                let mut file = self.open_file(name, true)?;
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes)?;
                self.write_beside(&bytes, Some(&file))?
            }
        };
        if let Err(error) = self.rename(new, self, name) {
            let _ = self.remove(&old);
            return Err(error);
        }
        Ok(old)
    }

    /// Removes what a crash left here.
    pub(super) fn remove_leftovers(&self) {
        for entry in std::fs::read_dir(self.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            if is_left_behind(&entry.file_name()) {
                let _ = self.remove(&entry.file_name());
            }
        }
    }
}

#[cfg(unix)]
mod unix {
    use std::ffi::OsStr;
    use std::fs::{File, Metadata, Permissions};
    use std::io::{Error, ErrorKind, Result};
    use std::os::fd::OwnedFd;
    use std::os::unix::fs::{fchown, MetadataExt, PermissionsExt};
    use std::path::{Component, Path, PathBuf};

    use rustix::fs::{
        fstat, linkat, mkdirat, open, openat, renameat, unlinkat, AtFlags, Mode, OFlags,
    };
    use rustix::io::Errno;

    /// Opening a folder must not need the right to list it.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    const SEARCH: OFlags = OFlags::PATH;
    /// `O_EXEC`, which is `O_SEARCH` for a folder.
    #[cfg(target_vendor = "apple")]
    const SEARCH: OFlags = OFlags::from_bits_retain(0x4000_0000);
    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    const SEARCH: OFlags = OFlags::empty();

    const FOLDER: OFlags = SEARCH
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);
    /// A pipe that took the place of a file must not hold the save up.
    const FILE: OFlags = OFlags::NOFOLLOW
        .union(OFlags::NONBLOCK)
        .union(OFlags::CLOEXEC);

    pub(in super::super) struct Folder {
        opened: OwnedFd,
        path: PathBuf,
    }

    impl Folder {
        /// Opens the folder `path` without following a link.
        pub(in super::super) fn open(path: &Path, create: bool) -> Result<Self> {
            let mut opened = open("/", FOLDER, Mode::empty())?;
            for part in path.components() {
                let name = match part {
                    Component::RootDir => continue,
                    Component::Normal(name) => name,
                    _ => return Err(ErrorKind::InvalidInput.into()),
                };
                opened = match openat(&opened, name, FOLDER, Mode::empty()) {
                    Err(Errno::NOENT) if create => {
                        match mkdirat(&opened, name, Mode::from_raw_mode(0o777)) {
                            Ok(()) | Err(Errno::EXIST) => {}
                            Err(error) => return Err(error.into()),
                        }
                        openat(&opened, name, FOLDER, Mode::empty())
                    }
                    folder => folder,
                }
                .map_err(link_is_gone)?;
            }
            Ok(Self {
                opened,
                path: path.to_owned(),
            })
        }

        pub(super) fn path(&self) -> &Path {
            &self.path
        }

        /// Whether the path still leads here, again without following a link.
        pub(in super::super) fn is_in_place(&self) -> bool {
            let now = Self::open(&self.path, false);
            let now = now.and_then(|now| Ok(fstat(&now.opened)?));
            let (Ok(now), Ok(opened)) = (now, fstat(&self.opened)) else {
                return false;
            };
            (now.st_dev, now.st_ino) == (opened.st_dev, opened.st_ino)
        }

        pub(in super::super) fn open_file(&self, name: &OsStr, write: bool) -> Result<File> {
            let how = match write {
                true => OFlags::RDWR,
                false => OFlags::RDONLY,
            };
            let file = openat(&self.opened, name, FILE | how, Mode::empty());
            Ok(file.map_err(link_is_gone)?.into())
        }

        /// A file that will hold the text of another one is not for everybody before it
        /// has the rights of that one.
        pub(super) fn create(&self, name: &OsStr, is_private: bool) -> Result<File> {
            let mode = if is_private { 0o600 } else { 0o666 };
            let how = FILE | OFlags::RDWR | OFlags::CREATE | OFlags::EXCL;
            Ok(openat(&self.opened, name, how, Mode::from_raw_mode(mode))?.into())
        }

        #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
        pub(super) fn exchange(&self, one: &OsStr, other: &OsStr) -> Result<()> {
            use rustix::fs::{renameat_with, RenameFlags};
            let flags = RenameFlags::EXCHANGE;
            Ok(renameat_with(
                &self.opened,
                one,
                &self.opened,
                other,
                flags,
            )?)
        }

        #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
        pub(super) fn exchange(&self, _: &OsStr, _: &OsStr) -> Result<()> {
            Err(ErrorKind::Unsupported.into())
        }

        pub(super) fn link(&self, name: &OsStr, other: &OsStr) -> Result<()> {
            let flags = AtFlags::empty();
            Ok(linkat(&self.opened, name, &self.opened, other, flags)?)
        }

        pub(in super::super) fn rename(&self, old: &OsStr, to: &Self, new: &OsStr) -> Result<()> {
            Ok(renameat(&self.opened, old, &to.opened, new)?)
        }

        /// Gives the file `old` the name `new` in the folder `to`. No other file may have
        /// that name.
        pub(in super::super) fn give(&self, old: &OsStr, to: &Self, new: &OsStr) -> Result<()> {
            #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
            {
                use rustix::fs::{renameat_with, RenameFlags};
                let flags = RenameFlags::NOREPLACE;
                match renameat_with(&self.opened, old, &to.opened, new, flags) {
                    Ok(()) => return Ok(()),
                    Err(Errno::EXIST) => return Err(ErrorKind::AlreadyExists.into()),
                    // Some disks cannot do this in one step.
                    Err(_) => {}
                }
            }
            match linkat(&self.opened, old, &to.opened, new, AtFlags::empty()) {
                Ok(()) => self.remove(old).inspect_err(|_| {
                    let _ = to.remove(new);
                }),
                Err(Errno::EXIST) => Err(ErrorKind::AlreadyExists.into()),
                // Some disks know no links.
                Err(_) => self.rename(old, to, new),
            }
        }

        pub(in super::super) fn remove(&self, name: &OsStr) -> Result<()> {
            Ok(unlinkat(&self.opened, name, AtFlags::empty())?)
        }
    }

    /// The path had no links, so one that is there now took the place of something.
    fn link_is_gone(error: Errno) -> Error {
        match error {
            Errno::LOOP => ErrorKind::NotFound.into(),
            error => error.into(),
        }
    }

    pub(in super::super) fn names_of(meta: &Metadata) -> u64 {
        meta.nlink()
    }

    /// Fails when `new` cannot stand in for `old`.
    pub(super) fn copy_attributes(old: &File, new: &File) -> Result<()> {
        let (from, to) = (old.metadata()?, new.metadata()?);
        let owner = (from.uid() != to.uid()).then_some(from.uid());
        let group = (from.gid() != to.gid()).then_some(from.gid());
        if owner.or(group).is_some() {
            fchown(new, owner, group)?;
        }
        copy_extended(old, new)?;
        // The system takes the right to run as somebody else from a file that is written.
        new.set_permissions(Permissions::from_mode(from.mode() & 0o1777))
    }

    #[cfg(target_vendor = "apple")]
    fn copy_extended(old: &File, new: &File) -> Result<()> {
        use std::os::fd::AsRawFd;
        let what = libc::COPYFILE_ACL | libc::COPYFILE_XATTR;
        // SAFETY: both descriptors are open, and a null state is allowed.
        let copied = unsafe {
            libc::fcopyfile(old.as_raw_fd(), new.as_raw_fd(), std::ptr::null_mut(), what)
        };
        match copied {
            0 => Ok(()),
            _ => Err(Error::last_os_error()),
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn copy_extended(old: &File, new: &File) -> Result<()> {
        use rustix::fs::{fgetxattr, flistxattr, fsetxattr, XattrFlags};
        // The system allows no longer list and no longer value.
        const LIMIT: usize = 64 * 1024;
        let (mut names, mut value) = (vec![0; LIMIT], vec![0; LIMIT]);
        let listed = match flistxattr(old, &mut names[..]) {
            Err(Errno::NOTSUP) => 0,
            listed => listed?,
        };
        for name in names[..listed].split(|byte| *byte == 0) {
            if name.is_empty() {
                continue;
            }
            let copied = fgetxattr(old, name, &mut value[..])
                .and_then(|length| fsetxattr(new, name, &value[..length], XattrFlags::empty()));
            match copied {
                // These are the system's own. A new file gets them from its folder.
                Err(_) if name.starts_with(b"security.") || name.starts_with(b"trusted.") => {}
                copied => copied?,
            }
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    fn copy_extended(_: &File, _: &File) -> Result<()> {
        Ok(())
    }
}

#[cfg(not(unix))]
mod other {
    use std::ffi::OsStr;
    use std::fs::{File, Metadata};
    use std::io::{ErrorKind, Result};
    use std::path::{Path, PathBuf};

    pub(in super::super) struct Folder {
        path: PathBuf,
        /// Where `path` led when it was opened.
        real: PathBuf,
    }

    impl Folder {
        pub(in super::super) fn open(path: &Path, create: bool) -> Result<Self> {
            if create {
                std::fs::create_dir_all(path)?;
            }
            Ok(Self {
                path: path.to_owned(),
                real: path.canonicalize()?,
            })
        }

        pub(super) fn path(&self) -> &Path {
            &self.path
        }

        pub(in super::super) fn is_in_place(&self) -> bool {
            self.path.canonicalize().is_ok_and(|now| now == self.real)
        }

        pub(in super::super) fn open_file(&self, name: &OsStr, write: bool) -> Result<File> {
            let path = self.path.join(name);
            if path.symlink_metadata()?.is_symlink() {
                return Err(ErrorKind::NotFound.into());
            }
            File::options().read(true).write(write).open(path)
        }

        pub(super) fn create(&self, name: &OsStr, _: bool) -> Result<File> {
            let mut how = File::options();
            how.read(true).write(true).create_new(true);
            how.open(self.path.join(name))
        }

        pub(super) fn exchange(&self, _: &OsStr, _: &OsStr) -> Result<()> {
            Err(ErrorKind::Unsupported.into())
        }

        pub(super) fn link(&self, name: &OsStr, other: &OsStr) -> Result<()> {
            std::fs::hard_link(self.path.join(name), self.path.join(other))
        }

        pub(in super::super) fn rename(&self, old: &OsStr, to: &Self, new: &OsStr) -> Result<()> {
            std::fs::rename(self.path.join(old), to.path.join(new))
        }

        pub(in super::super) fn give(&self, old: &OsStr, to: &Self, new: &OsStr) -> Result<()> {
            match to.path.join(new).symlink_metadata() {
                Ok(_) => Err(ErrorKind::AlreadyExists.into()),
                Err(_) => self.rename(old, to, new),
            }
        }

        pub(in super::super) fn remove(&self, name: &OsStr) -> Result<()> {
            std::fs::remove_file(self.path.join(name))
        }
    }

    pub(in super::super) fn names_of(_: &Metadata) -> u64 {
        1
    }

    pub(super) fn copy_attributes(_: &File, _: &File) -> Result<()> {
        Ok(())
    }
}
