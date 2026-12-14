//! Shared read-only custody for the daemon's operator key.

#[cfg(any(unix, windows))]
use std::io::Read;
use std::path::Path;

pub const OPERATOR_KEY_FILE: &str = "operator.key";

/// Open and validate the named key itself. On Unix `O_NOFOLLOW` closes the
/// check/open race for symlinks; metadata comes from the opened descriptor so
/// a rename between path inspection and read cannot substitute another file.
#[cfg(unix)]
pub fn read_operator_key(path: &Path) -> std::io::Result<String> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    use std::os::unix::fs::OpenOptionsExt;
    opts.custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let mut file = opts.open(path)?;
    validate_operator_key_file(&file)?;
    let mut existing = String::new();
    file.read_to_string(&mut existing)?;
    let trimmed = existing.trim().to_string();
    if trimmed.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "operator key is empty",
        ));
    }
    Ok(trimmed)
}

#[cfg(unix)]
pub fn validate_operator_key_file(file: &std::fs::File) -> std::io::Result<()> {
    let metadata = file.metadata()?;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.permissions().mode() & 0o7777 != 0o600
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "operator key must be a single-link owner-owned mode-0600 regular file",
        ));
    }
    Ok(())
}

#[cfg(windows)]
pub fn read_operator_key(path: &Path) -> std::io::Result<String> {
    let mut file = ocean_observatory::auth::windows_file::open(path)?;
    let mut existing = String::new();
    file.read_to_string(&mut existing)?;
    let key = existing.trim();
    if key.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "operator key is empty",
        ));
    }
    Ok(key.to_owned())
}

#[cfg(not(any(unix, windows)))]
pub fn read_operator_key(_path: &Path) -> std::io::Result<String> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "operator key security verification is unavailable on this platform",
    ))
}
