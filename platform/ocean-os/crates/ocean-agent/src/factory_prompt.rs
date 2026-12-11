//! Bounded checkout-root instruction capture for a future restricted factory
//! executor. This does not authenticate the checkout lease or execute a turn.
use std::{fs::File, io};

const MAX_FILE_BYTES: usize = 64 * 1024;
const MAX_TOTAL_BYTES: usize = 96 * 1024;

/// Exact UTF-8 contents of the two optional root files, without ancestor reads.
#[derive(PartialEq, Eq)]
pub struct FactoryInstructions {
    pub(crate) agents: Option<String>,
    pub(crate) claude: Option<String>,
}

/// Capture only the two fixed direct children of an already-open checkout
/// directory. The caller must verify that this descriptor is the leased checkout
/// and must keep the checkout immutable during execution. This is synchronous
/// filesystem I/O; async callers must use a blocking worker.
#[cfg(unix)]
pub fn capture_instructions(checkout: &File) -> io::Result<FactoryInstructions> {
    use rustix::fs::{openat, statat, AtFlags, FileType, Mode, OFlags};
    use rustix::io::Errno;
    use std::{io::Read, os::unix::fs::MetadataExt};

    fn invalid() -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "unsafe factory instruction file",
        )
    }
    fn same(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
        a.is_file()
            && b.is_file()
            && a.uid() == b.uid()
            && a.nlink() == 1
            && b.nlink() == 1
            && a.dev() == b.dev()
            && a.ino() == b.ino()
            && a.len() == b.len()
            && a.mtime() == b.mtime()
            && a.mtime_nsec() == b.mtime_nsec()
            && a.ctime() == b.ctime()
            && a.ctime_nsec() == b.ctime_nsec()
    }
    fn capture(dir: &File, name: &str) -> io::Result<Option<String>> {
        let flags =
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOCTTY;
        let descriptor = match openat(dir, name, flags, Mode::empty()) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Ok(None),
            Err(error) => return Err(io::Error::from_raw_os_error(error.raw_os_error())),
        };
        let mut file: File = descriptor.into();
        let before = file.metadata()?;
        if !before.is_file()
            || before.uid() != rustix::process::geteuid().as_raw()
            || before.nlink() != 1
            || before.len() > MAX_FILE_BYTES as u64
        {
            return Err(invalid());
        }
        let mut bytes = Vec::new();
        (&mut file)
            .take((MAX_FILE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        let after = file.metadata()?;
        if bytes.len() > MAX_FILE_BYTES
            || !same(&before, &after)
            || bytes.len() as u64 != after.len()
        {
            return Err(invalid());
        }
        // Ensure the name still points to this same regular inode; a concurrent
        // rename or symlink substitution cannot silently change the capture.
        let named = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| invalid())?;
        if FileType::from_raw_mode(named.st_mode) != FileType::RegularFile
            || named.st_dev as u64 != after.dev()
            || named.st_ino as u64 != after.ino()
            || named.st_nlink != 1
        {
            return Err(invalid());
        }
        String::from_utf8(bytes).map(Some).map_err(|_| invalid())
    }

    let directory = checkout.metadata()?;
    if !directory.is_dir() || directory.uid() != rustix::process::geteuid().as_raw() {
        return Err(invalid());
    }
    let agents = capture(checkout, "AGENTS.md")?;
    let claude = capture(checkout, "CLAUDE.md")?;
    if agents.as_ref().map_or(0, String::len) + claude.as_ref().map_or(0, String::len)
        > MAX_TOTAL_BYTES
    {
        return Err(invalid());
    }
    Ok(FactoryInstructions { agents, claude })
}

/// Descriptor-relative no-follow capture is not implemented on this platform.
#[cfg(not(unix))]
pub fn capture_instructions(_checkout: &File) -> io::Result<FactoryInstructions> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "factory instruction capture unavailable",
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn reads_only_fixed_checkout_children_and_accepts_absent_files() {
        let temp = tempfile::tempdir().unwrap();
        let checkout = temp.path().join("checkout");
        std::fs::create_dir(&checkout).unwrap();
        std::fs::write(temp.path().join("AGENTS.md"), "outside").unwrap();
        std::fs::write(checkout.join("AGENTS.md"), "checkout rules\n").unwrap();
        let directory = File::open(&checkout).unwrap();
        assert!(
            capture_instructions(&directory).unwrap()
                == FactoryInstructions {
                    agents: Some("checkout rules\n".into()),
                    claude: None
                }
        );
        std::fs::write(checkout.join("CLAUDE.md"), "other rules").unwrap();
        assert_eq!(
            capture_instructions(&directory).unwrap().claude.as_deref(),
            Some("other rules")
        );
    }

    #[test]
    fn refuses_symlink_hardlink_special_and_oversized_sources() {
        let temp = tempfile::tempdir().unwrap();
        let checkout = temp.path().join("checkout");
        std::fs::create_dir(&checkout).unwrap();
        let secret = temp.path().join("secret");
        std::fs::write(&secret, "PRIVATE_SECRET").unwrap();
        let directory = File::open(&checkout).unwrap();
        symlink(&secret, checkout.join("AGENTS.md")).unwrap();
        assert!(capture_instructions(&directory).is_err());
        std::fs::remove_file(checkout.join("AGENTS.md")).unwrap();
        std::fs::hard_link(&secret, checkout.join("AGENTS.md")).unwrap();
        assert!(capture_instructions(&directory).is_err());
        std::fs::remove_file(checkout.join("AGENTS.md")).unwrap();
        std::fs::create_dir(checkout.join("AGENTS.md")).unwrap();
        assert!(capture_instructions(&directory).is_err());
        std::fs::remove_dir(checkout.join("AGENTS.md")).unwrap();
        assert!(std::process::Command::new("mkfifo")
            .arg(checkout.join("AGENTS.md"))
            .status()
            .unwrap()
            .success());
        assert!(capture_instructions(&directory).is_err());
        std::fs::remove_file(checkout.join("AGENTS.md")).unwrap();
        std::fs::write(checkout.join("AGENTS.md"), [0xff]).unwrap();
        assert!(capture_instructions(&directory).is_err());
        std::fs::write(checkout.join("AGENTS.md"), vec![b'x'; MAX_FILE_BYTES + 1]).unwrap();
        assert!(capture_instructions(&directory).is_err());
        std::fs::write(checkout.join("AGENTS.md"), vec![b'x'; MAX_FILE_BYTES]).unwrap();
        std::fs::write(checkout.join("CLAUDE.md"), vec![b'y'; MAX_FILE_BYTES]).unwrap();
        assert!(capture_instructions(&directory).is_err());
        assert_eq!(std::fs::read(&secret).unwrap(), b"PRIVATE_SECRET");
        assert!(capture_instructions(&File::open(&secret).unwrap()).is_err());
    }
}
