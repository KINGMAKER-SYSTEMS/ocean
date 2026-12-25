//! Opening a file only where its path says it is.

use std::{fs::File, io, path::Path};

/// Open a regular file through real folders only. A link anywhere in the path is
/// an error, also one that takes the place of a folder meanwhile.
pub fn open_regular(path: &Path) -> io::Result<File> {
    open(path).map(|(file, _)| file)
}

/// [`open_regular`] for a file that has no second name elsewhere on the disk.
pub fn open_unlinked(path: &Path) -> io::Result<File> {
    match open(path)? {
        (file, 1) => Ok(file),
        _ => Err(io::Error::other("expected a regular file without links")),
    }
}

/// The file and how many names it has.
#[cfg(unix)]
fn open(path: &Path) -> io::Result<(File, u64)> {
    use rustix::fs::{open, openat, statat, AtFlags, FileType, Mode, OFlags};
    use std::{os::unix::fs::MetadataExt, path::Component};

    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    // A folder on the way may be one that its owner lets nobody list.
    #[cfg(target_os = "linux")]
    let folder_flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::DIRECTORY;
    #[cfg(not(target_os = "linux"))]
    let folder_flags = flags | OFlags::DIRECTORY;
    let (Some(parent), Some(name), true) = (path.parent(), path.file_name(), path.is_absolute())
    else {
        return Err(io::Error::other("expected the whole path of a file"));
    };
    let mut folder = open("/", folder_flags, Mode::empty())?;
    for part in parent.components() {
        match part {
            Component::RootDir => {}
            Component::Normal(name) => {
                folder = openat(&folder, name, folder_flags, Mode::empty())?;
            }
            _ => return Err(io::Error::other("expected the whole path of a file")),
        }
    }

    let not_regular = || io::Error::other("expected a regular file");
    let stat = statat(&folder, name, AtFlags::SYMLINK_NOFOLLOW)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(not_regular());
    }
    let file = File::from(openat(
        &folder,
        name,
        flags | OFlags::NONBLOCK | OFlags::NOCTTY,
        Mode::empty(),
    )?);
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(not_regular());
    }
    let names = metadata.nlink();
    Ok((file, names))
}

#[cfg(windows)]
fn open(path: &Path) -> io::Result<(File, u64)> {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, GetFileType, BY_HANDLE_FILE_INFORMATION,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_TYPE_DISK,
    };

    // Pin each parent while opening its children. Denying write and delete
    // sharing prevents changing an inspected parent into a junction or moving
    // it aside while the next component is opened.
    let mut parents = Vec::new();
    let ancestors: Vec<_> = path
        .ancestors()
        .take_while(|part| part.has_root())
        .collect();
    for current in ancestors.into_iter().rev() {
        let is_leaf = current == path;
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(current)?;
        let handle = file.as_raw_handle();
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the file owns a live handle and info is writable.
        if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let is_dir = info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other("the path must not contain reparse points"));
        }
        if !is_leaf && is_dir {
            parents.push(file);
        } else if is_leaf && !is_dir
            // SAFETY: the file still owns the handle.
            && unsafe { GetFileType(handle) } == FILE_TYPE_DISK
        {
            return Ok((file, info.nNumberOfLinks.into()));
        } else {
            return Err(io::Error::other("expected a directory or a regular file"));
        }
    }
    Err(io::Error::other("missing path"))
}

#[cfg(not(any(unix, windows)))]
fn open(_path: &Path) -> io::Result<(File, u64)> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "reads without links are unavailable",
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use std::{fs, os::unix::fs::symlink};

    use super::*;

    #[test]
    fn a_link_anywhere_in_the_path_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("real/folder")).unwrap();
        let file = root.join("real/folder/file");
        fs::write(&file, "text").unwrap();
        open_unlinked(&file).unwrap();

        symlink(root.join("real"), root.join("linked")).unwrap();
        symlink(&file, root.join("real/linked")).unwrap();
        for path in ["linked/folder/file", "real/linked", "real/folder", "none"] {
            assert!(open_regular(&root.join(path)).is_err(), "{path}");
        }
        for path in ["real/folder/../folder/file", "real/folder/./file/.."] {
            assert!(open_regular(&root.join(path)).is_err(), "{path}");
        }
        assert!(open_regular(Path::new("real/folder/file")).is_err());

        fs::hard_link(&file, root.join("second-name")).unwrap();
        open_regular(&file).unwrap();
        assert!(open_unlinked(&file).is_err());
    }
}
