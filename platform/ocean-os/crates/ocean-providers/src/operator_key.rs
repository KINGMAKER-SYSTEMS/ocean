//! Shared read-only custody for the daemon's operator key.

#[cfg(any(unix, windows))]
use std::io::Read;
use std::path::Path;

pub const OPERATOR_KEY_FILE: &str = "operator.key";

/// Whether `url` is on this machine. A client sends the operator key nowhere else.
pub fn is_loopback_url(url: &reqwest::Url) -> bool {
    // The parser has already normalised numeric spellings; brackets remain on IPv6.
    let loopback = url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    loopback && matches!(url.scheme(), "http" | "https")
}

/// The key in `file` for a request to `url`. `None` when that is another machine, or
/// when this account has no key.
pub fn operator_key_for(url: &str, file: &Path) -> Option<String> {
    let here = reqwest::Url::parse(url).is_ok_and(|url| is_loopback_url(&url));
    here.then(|| read_operator_key(file).ok())?
}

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

#[cfg(all(test, unix))]
mod tests {
    use super::{
        is_loopback_url, read_operator_key, validate_operator_key_file, OPERATOR_KEY_FILE,
    };
    use std::fs::{self, File, Permissions};
    use std::io::ErrorKind;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::path::{Path, PathBuf};

    fn write_key(dir: &Path, contents: &str, mode: u32) -> PathBuf {
        let path = dir.join(OPERATOR_KEY_FILE);
        fs::write(&path, contents).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn operator_key_is_only_sent_to_loopback_daemons() {
        let is_loopback = |url: &str| is_loopback_url(&reqwest::Url::parse(url).unwrap());
        for url in [
            "http://127.0.0.1:4780/v1/extensions/install",
            "http://LOCALHOST:4780/v1/models/load",
            "http://[::1]:4780/",
            "https://127.9.9.9/",
        ] {
            assert!(is_loopback(url), "{url}");
        }
        for url in [
            "http://192.0.2.1:4780/v1/extensions/install",
            "https://daemon.example.com/",
            "http://localhost.example.com/",
            "http://127.0.0.1.example.com/",
            "http://127.0.0.1@example.com/",
            "http://0.0.0.0:4780/",
            "ftp://127.0.0.1/",
        ] {
            assert!(!is_loopback(url), "{url}");
        }
    }

    #[test]
    fn trims_surrounding_whitespace() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_key(dir.path(), "  key\n", 0o600);
        assert_eq!(read_operator_key(&path).unwrap(), "key");
    }

    #[test]
    fn accepts_private_file_handle() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_key(dir.path(), "key", 0o600);
        let file = File::open(path).unwrap();
        validate_operator_key_file(&file).unwrap();
    }

    #[test]
    fn rejects_whitespace_only_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_key(dir.path(), " \t\n", 0o600);
        let err = read_operator_key(&path).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn rejects_group_or_world_readable_key() {
        let dir = tempfile::tempdir().unwrap();
        for mode in [0o644, 0o640] {
            let path = write_key(dir.path(), "key", mode);
            let err = read_operator_key(&path).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::PermissionDenied, "mode {mode:04o}");
        }
    }

    #[test]
    fn refuses_to_follow_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_key(dir.path(), "key", 0o600);
        let link = dir.path().join("link");
        symlink(path, &link).unwrap();
        let err = read_operator_key(&link).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ELOOP));
    }

    #[test]
    fn rejects_key_with_second_hard_link() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_key(dir.path(), "key", 0o600);
        fs::hard_link(&path, dir.path().join("link")).unwrap();
        let err = read_operator_key(&path).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
    }

    #[test]
    fn rejects_directory() {
        let dir = tempfile::tempdir().unwrap();
        let err = read_operator_key(dir.path()).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
    }
}
