//! Small helpers for crash-durable file replacement.
//!
//! The idiom throughout this crate is: write a temp sibling, fsync it,
//! then `rename` it over the target so a crash mid-write can never
//! corrupt an existing good file. That idiom is *atomic* but not, on its
//! own, *durable*: POSIX guarantees the temp file's contents survive a
//! power loss once it is fsynced, but the directory entry created by the
//! `rename` is only durable once the containing directory is itself
//! fsynced. Without that final step a power loss shortly after a save can
//! silently revert the target to its previous contents even though the
//! write "succeeded". These helpers close that gap.

use std::io::Write as _;
use std::path::Path;

/// Serialize cooperating threads and processes on a stable sibling inode, until
/// the returned handle closes. Never remove the lock file: replacement would let
/// writers lock different inodes.
pub(crate) fn lock(path: &Path) -> std::io::Result<std::fs::File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    fs2::FileExt::lock_exclusive(&file)?;
    Ok(file)
}

/// Replace `target` with `contents`: a reader, or a crash, finds the old file
/// or the new one. An existing file keeps its permissions; a new one is
/// readable by its owner only.
pub(crate) fn replace(target: &Path, contents: impl AsRef<[u8]>) -> std::io::Result<()> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = target.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    let replaced =
        write_beside(target, &tmp, contents.as_ref()).and_then(|()| durable_rename(&tmp, target));
    if replaced.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    replaced
}

fn write_beside(target: &Path, tmp: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(tmp)?;
    if let Ok(existing) = std::fs::metadata(target) {
        file.set_permissions(existing.permissions())?;
    }
    file.write_all(contents)?;
    file.sync_all()
}

/// Best-effort fsync of the directory containing `path`.
///
/// On unix, opening a directory read-only yields a descriptor whose
/// `fsync` flushes the directory's own metadata — the pending `rename`
/// entry — to stable storage. Directory fsync is not portable (Windows
/// cannot open a directory as a file), so this is a no-op off unix, where
/// the temp+rename idiom is not used for durability anyway.
#[cfg(unix)]
pub(crate) fn fsync_parent_dir(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        // A bare filename has an empty parent, meaning the cwd.
        let dir = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        std::fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn fsync_parent_dir(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Rename `tmp` onto `target`, then fsync the containing directory so the
/// rename is durable across power loss.
///
/// The caller MUST have already fsynced `tmp` (e.g. via
/// [`std::fs::File::sync_all`]) so the renamed file's contents are stable
/// before the directory entry is made durable.
pub(crate) fn durable_rename(tmp: &Path, target: &Path) -> std::io::Result<()> {
    std::fs::rename(tmp, target)?;
    fsync_parent_dir(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_swaps_the_whole_file_and_leaves_no_temp_behind() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("new");
        let target = folder.join("state.toml");
        for contents in ["first, and longer", "second"] {
            replace(&target, contents).unwrap();
            assert_eq!(std::fs::read_to_string(&target).unwrap(), contents);
        }
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);

        // A folder is in the way.
        assert!(replace(&folder, "third").is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn replace_makes_new_files_private_and_keeps_the_mode_of_old_ones() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("state.toml");
        let mode = || std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        replace(&target, "first").unwrap();
        assert_eq!(mode(), 0o600);
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        replace(&target, "second").unwrap();
        assert_eq!(mode(), 0o644);
    }

    #[test]
    fn durable_rename_replaces_target_and_consumes_temp() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("state.json");
        std::fs::write(&target, "old").unwrap();

        let tmp = dir.path().join(".state.json.tmp");
        {
            let mut file = std::fs::File::create(&tmp).unwrap();
            file.write_all(b"new").unwrap();
            file.sync_all().unwrap();
        }

        durable_rename(&tmp, &target).unwrap();

        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        assert!(!tmp.exists(), "temp must be renamed away");
    }

    #[test]
    fn fsync_parent_dir_handles_bare_filename() {
        // A path with an empty parent (a bare filename) must resolve to the
        // cwd rather than erroring; the cwd always exists during tests.
        fsync_parent_dir(Path::new("some-file-name")).unwrap();
    }
}
