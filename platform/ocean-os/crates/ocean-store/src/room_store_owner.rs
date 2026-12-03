//! Cooperative, inode-keyed ownership for supported Room store openers.
//!
//! SQLite uses fcntl locks itself on macOS, so locking the database inode with
//! flock also blocks SQLite. A distinct owner-only lock file named from the
//! database device/inode gives all supported path aliases the same lock while
//! leaving SQLite's own locking alone. Direct SQLite users that do not call
//! this crate are outside this cooperative boundary.
use std::{
    fs::{File, OpenOptions},
    io,
    path::Path,
};

#[cfg(unix)]
pub(super) fn acquire(path: &Path, exclusive: bool) -> io::Result<File> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
    // SAFETY: geteuid is a side-effect-free OS identity query.
    let uid = unsafe { libc::geteuid() };
    let directory = std::path::PathBuf::from(format!("/tmp/ocean-room-store-locks-{uid}"));
    match std::fs::DirBuilder::new().mode(0o700).create(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let parent = std::fs::symlink_metadata(&directory)?;
    if !parent.is_dir()
        || parent.file_type().is_symlink()
        || parent.uid() != uid
        || parent.mode() & 0o077 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe Room store lock directory",
        ));
    }
    let db = std::fs::metadata(path)?;
    if !db.is_file() || db.uid() != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "invalid Room store owner",
        ));
    }
    let lock_path = directory.join(format!("{:x}-{:x}.lock", db.dev(), db.ino()));
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&lock_path)?;
    let metadata = lock.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != uid
        || metadata.nlink() != 1
        || metadata.mode() & 0o077 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe Room store lock file",
        ));
    }
    if exclusive {
        fs2::FileExt::try_lock_exclusive(&lock)?;
    } else {
        fs2::FileExt::try_lock_shared(&lock)?;
    }
    let named = std::fs::symlink_metadata(&lock_path)?;
    let after = std::fs::metadata(path)?;
    if !named.is_file()
        || named.file_type().is_symlink()
        || named.dev() != metadata.dev()
        || named.ino() != metadata.ino()
        || after.dev() != db.dev()
        || after.ino() != db.ino()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Room store lock or database changed during open",
        ));
    }
    Ok(lock)
}

#[cfg(not(unix))]
pub(super) fn acquire(_path: &Path, _exclusive: bool) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Room store cooperative ownership unavailable",
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use crate::{RoomStore, SqliteRoomStore};
    use ocean_core::RoomKey;

    #[test]
    fn shared_openers_block_owner_and_owner_blocks_all_openers_until_drop() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rooms.db");
        let first = SqliteRoomStore::open(&path).unwrap();
        let second = SqliteRoomStore::open(&path).unwrap();
        assert!(SqliteRoomStore::open_multiplayer_exclusive(&path).is_err());
        drop(first);
        assert!(SqliteRoomStore::open_multiplayer_exclusive(&path).is_err());
        drop(second);
        let mut owner = SqliteRoomStore::open_multiplayer_exclusive(&path).unwrap();
        assert!(owner.has_multiplayer_exclusive_ownership());
        let key = RoomKey::new("owner");
        owner
            .create(key.clone(), "Owner", None, chrono::Utc::now())
            .unwrap();
        assert!(SqliteRoomStore::open(&path).is_err());
        assert!(SqliteRoomStore::open_multiplayer_exclusive(&path).is_err());
        drop(owner);
        let reopened = SqliteRoomStore::open(&path).unwrap();
        assert!(reopened.get(&key).unwrap().is_some());
        drop(reopened);
        assert!(SqliteRoomStore::open_multiplayer_exclusive(&path).is_ok());
        assert!(!SqliteRoomStore::open_in_memory().unwrap().has_multiplayer_exclusive_ownership());
    }

    #[test]
    fn hardlink_and_symlink_aliases_contend_on_the_same_database_inode() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rooms.db");
        let owner = SqliteRoomStore::open_multiplayer_exclusive(&path).unwrap();
        let hardlink = dir.path().join("hardlink.db");
        let symlink_path = dir.path().join("symlink.db");
        std::fs::hard_link(&path, &hardlink).unwrap();
        symlink(&path, &symlink_path).unwrap();
        assert!(SqliteRoomStore::open(&hardlink).is_err());
        assert!(SqliteRoomStore::open(&symlink_path).is_err());
        drop(owner);
        let shared = SqliteRoomStore::open(&hardlink).unwrap();
        assert!(SqliteRoomStore::open_multiplayer_exclusive(&path).is_err());
        drop(shared);
        assert!(SqliteRoomStore::open_multiplayer_exclusive(&symlink_path).is_ok());
    }

    #[test]
    fn child_opener_probe() {
        let Some(path) = std::env::var_os("OCEAN_TEST_ROOM_OWNER_CHILD") else {
            return;
        };
        assert!(SqliteRoomStore::open(path).is_err());
    }

    #[test]
    fn independent_process_cannot_open_while_multiplayer_owner_is_alive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rooms.db");
        let owner = SqliteRoomStore::open_multiplayer_exclusive(&path).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "room_store_owner::tests::child_opener_probe",
                "--nocapture",
            ])
            .env("OCEAN_TEST_ROOM_OWNER_CHILD", &path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "child probe failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        drop(owner);
        assert!(SqliteRoomStore::open(&path).is_ok());
    }

    #[test]
    fn child_exclusive_exit_probe() {
        let Some(path) = std::env::var_os("OCEAN_TEST_ROOM_OWNER_EXIT") else {
            return;
        };
        let _owner = SqliteRoomStore::open_multiplayer_exclusive(path).unwrap();
        // Simulate an abrupt process exit: Rust destructors do not run, so the
        // OS must release the advisory lock when it closes process handles.
        std::process::exit(0);
    }

    #[test]
    fn abrupt_owner_exit_releases_lock_for_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rooms.db");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "room_store_owner::tests::child_exclusive_exit_probe",
                "--nocapture",
            ])
            .env("OCEAN_TEST_ROOM_OWNER_EXIT", &path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "child probe failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(SqliteRoomStore::open_multiplayer_exclusive(&path).is_ok());
    }
}
