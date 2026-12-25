//! Where the files that chats download are kept: one folder for every chat, all
//! of them under one root.
//!
//! Chrome does not write there itself. It gets a directory next to those folders
//! that goes away with it, like its profile, and a file moves to its chat when it
//! is complete. So nothing half-written is ever left in a chat's folder.

use std::fmt::Write;
use std::fs::{self, DirBuilder, DirEntry, File, Metadata};
use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::error::BrowserError;
use crate::launch::{create_session_dir, PrivateDir};

/// How many bytes one chat may keep.
pub(crate) const CHAT_LIMIT: u64 = 500_000_000;
/// How long a file is kept.
const KEEP: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// What the name of every chat's folder starts with.
const CHAT_PREFIX: &str = "chat-";
/// How many bytes of a file's name are used, without its ending.
const MAX_STEM: usize = 200;

/// The folder of one chat. Whatever is not a small letter, a digit or `-` is
/// written as its number, so that no name leads out of `root` and no two chats
/// have the same folder, not even on a disk that ignores case.
pub fn chat_folder(root: &Path, chat: &str) -> PathBuf {
    let mut name = String::from(CHAT_PREFIX);
    for byte in chat.bytes() {
        match byte {
            b'a'..=b'z' | b'0'..=b'9' | b'-' => name.push(byte.into()),
            _ => write!(name, "%{byte:02x}").expect("a string takes everything"),
        }
    }
    root.join(name)
}

/// Delete the files that chats have had for longer than a week.
pub fn remove_old_files(root: &Path) {
    remove_files_before(root, SystemTime::now() - KEEP);
}

fn entries(folder: &Path) -> impl Iterator<Item = DirEntry> {
    fs::read_dir(folder).into_iter().flatten().flatten()
}

/// Delete the files that chats have had since before `limit`. What is not in the
/// folder of a chat stays.
pub fn remove_files_before(root: &Path, limit: SystemTime) {
    for chat in entries(root) {
        if !chat.file_name().to_string_lossy().starts_with(CHAT_PREFIX) {
            continue;
        }
        if chat.file_type().is_ok_and(|kind| kind.is_dir()) {
            remove_old(&chat, limit);
        }
    }
}

/// Delete this file if it is old. Of a folder, delete the old files in it, and
/// itself once it is old and empty: a file further down may be newer.
fn remove_old(entry: &DirEntry, limit: SystemTime) {
    // This is the entry itself: links are not followed.
    let Ok(found) = entry.metadata() else {
        return;
    };
    if found.is_dir() {
        for inner in entries(&entry.path()) {
            remove_old(&inner, limit);
        }
    }
    if changed(&found) >= limit {
        return;
    }
    let removed = match found.is_dir() {
        true => fs::remove_dir(entry.path()),
        false => fs::remove_file(entry.path()),
    };
    match removed {
        Err(error) if error.kind() != ErrorKind::DirectoryNotEmpty => {
            tracing::warn!(%error, "could not delete an old downloaded file");
        }
        _ => {}
    }
}

/// When this was put where it is. An unpacked archive brings old dates with it;
/// this one cannot be set.
#[cfg(unix)]
fn changed(file: &Metadata) -> SystemTime {
    let seconds = std::os::unix::fs::MetadataExt::ctime(file);
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds.try_into().unwrap_or(0))
}

#[cfg(not(unix))]
fn changed(file: &Metadata) -> SystemTime {
    file.modified().unwrap_or_else(|_| SystemTime::now())
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(dir)
}

/// The directory that one Chrome writes its downloads to.
pub(crate) fn incoming_dir(root: &Path) -> Result<PrivateDir, BrowserError> {
    create_private_dir(root)
        .map_err(|error| BrowserError::Launch(format!("no folder for downloads: {error}")))?;
    create_session_dir(root)
}

/// The bytes that the files in this folder take.
pub(crate) fn size(folder: &Path) -> u64 {
    let files = entries(folder).filter_map(|entry| entry.metadata().ok());
    files.filter(Metadata::is_file).map(|file| file.len()).sum()
}

/// Move a complete file into `folder` under `name`, or `name (1)` and so on when
/// that is taken. Never replaces a file.
pub(crate) fn store(file: &Path, folder: &Path, name: &str) -> std::io::Result<PathBuf> {
    create_private_dir(folder)?;
    let (stem, ending) = split(name);
    for n in 0..10_000 {
        let path = folder.join(match n {
            0 => format!("{stem}{ending}"),
            n => format!("{stem} ({n}){ending}"),
        });
        match File::create_new(&path) {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
        // The name is ours now. Another disk needs a copy.
        let moved = fs::rename(file, &path)
            .or_else(|_| fs::copy(file, &path).and_then(|_| fs::remove_file(file)));
        if let Err(error) = moved {
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        return Ok(path);
    }
    Err(Error::new(ErrorKind::AlreadyExists, "every name is taken"))
}

/// A name that a server sent, as far as a file here may have it.
pub(crate) fn file_name(name: &str) -> String {
    let (stem, ending) = split(name);
    format!("{stem}{ending}")
}

/// The last part of a name as its stem and its ending with the dot.
fn split(name: &str) -> (&str, &str) {
    let name = Path::new(name).file_name().and_then(|name| name.to_str());
    let name = name.unwrap_or("download");
    let (stem, ending) = match name.rfind('.') {
        Some(dot) if dot > 0 && name.len() - dot <= 20 => name.split_at(dot),
        _ => (name, ""),
    };
    let ends = stem.char_indices().map(|(i, c)| i + c.len_utf8());
    let end = ends.take_while(|end| *end <= MAX_STEM).last();
    (&stem[..end.unwrap_or(0)], ending)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let dir = create_session_dir(&std::env::temp_dir()).unwrap();
            let path = dir.path().with_extension("files");
            fs::rename(dir.path(), &path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn no_two_chats_share_a_folder_and_none_leaves_the_root() {
        let root = Path::new("/files");
        let chats = [
            "4f-1a", "", ".", "..", "../x", "a/b", "a%2fb", "A", "a", "\u{e9}",
        ];
        let folders: std::collections::HashSet<_> =
            chats.iter().map(|chat| chat_folder(root, chat)).collect();
        assert_eq!(folders.len(), chats.len());
        for folder in &folders {
            assert_eq!(folder.parent(), Some(root), "{folder:?}");
            let name = folder.file_name().unwrap().to_str().unwrap();
            assert!(name.starts_with("chat-") && name.is_ascii(), "{name}");
        }
        assert!(folders.contains(Path::new("/files/chat-4f-1a")));
    }

    #[test]
    fn a_stored_file_never_replaces_another_or_leaves_its_folder() {
        let scratch = Scratch::new();
        let folder = scratch.0.join("chat-a");
        let long = format!("{}.tar", "\u{e9}".repeat(300));
        for (name, stored) in [
            ("report.pdf", "report.pdf"),
            ("report.pdf", "report (1).pdf"),
            ("report.pdf", "report (2).pdf"),
            ("../../out", "out"),
            ("..", "download"),
            (".hidden", ".hidden"),
            (&long, &format!("{}.tar", "\u{e9}".repeat(100))),
        ] {
            let file = scratch.0.join("incoming");
            fs::write(&file, stored).unwrap();
            assert_eq!(store(&file, &folder, name).unwrap(), folder.join(stored));
            assert!(!file.exists());
        }
        for entry in fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), name);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&folder).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    #[test]
    fn a_new_file_in_an_old_folder_is_kept() {
        let scratch = Scratch::new();
        let unpacked = scratch.0.join("chat-a/unpacked");
        fs::create_dir_all(unpacked.join("deep")).unwrap();
        for name in ["old", "deep/old", "deep/edited"] {
            fs::write(unpacked.join(name), "1").unwrap();
        }
        // These times have whole seconds.
        std::thread::sleep(Duration::from_millis(1_100));
        fs::write(unpacked.join("deep/edited"), "2").unwrap();
        let limit = changed(&fs::metadata(unpacked.join("deep/edited")).unwrap());
        remove_files_before(&scratch.0, limit);
        assert_eq!(
            fs::read_to_string(unpacked.join("deep/edited")).unwrap(),
            "2"
        );
        assert!(!unpacked.join("old").exists() && !unpacked.join("deep/old").exists());
    }

    #[test]
    fn only_old_files_of_chats_are_deleted() {
        let scratch = Scratch::new();
        let (root, outside) = (scratch.0.join("files"), scratch.0.join("outside"));
        fs::create_dir_all(root.join("chat-a/unpacked")).unwrap();
        fs::create_dir_all(root.join("ocean-chrome-1-1-1")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(root.join("chat-a/one"), "1").unwrap();
        fs::write(root.join("chat-a/unpacked/two"), "2").unwrap();
        fs::write(root.join("ocean-chrome-1-1-1/running"), "3").unwrap();
        fs::write(root.join("a file"), "4").unwrap();
        fs::write(outside.join("kept"), "5").unwrap();
        #[cfg(unix)]
        for link in ["chat-link", "chat-a/link"] {
            std::os::unix::fs::symlink(&outside, root.join(link)).unwrap();
        }

        remove_old_files(&root);
        assert!(root.join("chat-a/one").exists() && root.join("chat-a/unpacked/two").exists());

        remove_files_before(&root, SystemTime::now() + Duration::from_secs(5));
        assert!(!root.join("chat-a").exists());
        assert!(root.join("ocean-chrome-1-1-1/running").exists());
        assert!(root.join("a file").exists() && outside.join("kept").exists());
    }
}
