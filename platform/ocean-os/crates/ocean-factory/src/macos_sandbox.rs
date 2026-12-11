//! A deliberately offline Seatbelt profile for evaluating the worker boundary.
//!
//! This is not a production runner: a launcher must also bind the checkout
//! descriptor, close inherited descriptors, securely provision the harness and
//! its credentials, and prove the runtime's network and IPC requirements. Do
//! not use this profile as evidence that any harness is safe to execute.

/// Use with `sandbox-exec -D CHECKOUT=<verified checkout> -p PROFILE`.
/// No host home, Keychain Mach service, network, or unrelated writes are
/// admitted. The checkout parameter must be supplied by trusted launcher code,
/// never by a remote request.
pub const OFFLINE_PROFILE: &str = r#"
(version 1)
(deny default)
(allow process-exec)
(allow process-fork)
(allow sysctl-read)
(allow file-read-metadata)
(allow file-read* (literal "/") (subpath "/usr/lib") (subpath "/usr/bin")
  (subpath "/System/Library") (subpath "/bin") (subpath "/dev/fd")
  (literal "/dev/null") (literal "/dev/random") (literal "/dev/urandom")
  (subpath (param "CHECKOUT")))
(allow file-write* (subpath "/dev/fd") (literal "/dev/null") (subpath (param "CHECKOUT")))
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::{fs::symlink, io::AsRawFd, process::CommandExt};
    use std::process::Command;

    /// Shows why checking a reservation and fchdir alone cannot bind a
    /// path-based sandbox profile to the originally leased inode.
    #[test]
    fn descriptor_cwd_does_not_bind_a_replaced_sandbox_path() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let checkout = root.path().join("checkout");
        std::fs::create_dir(&checkout).unwrap();
        let checkout = checkout.canonicalize().unwrap();
        std::fs::write(checkout.join("marker"), "leased inode").unwrap();
        let leased = std::fs::File::open(&checkout).unwrap();
        let secret = root.path().join("host-secret-canary");
        std::fs::write(&secret, "host credential canary").unwrap();
        let leased_fd = leased.as_raw_fd();
        let mut child = Command::new("/usr/bin/sandbox-exec");
        child
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .arg("-D")
            .arg(format!("CHECKOUT={}", checkout.display()))
            .args([
                "-p",
                OFFLINE_PROFILE,
                "/bin/sh",
                "-c",
                "printf 'ready\\n'; IFS= read -r x; /bin/cat \"$1\"",
                "fixture",
            ])
            .arg(checkout.join("exposed"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        unsafe {
            child.pre_exec(move || {
                if libc::fchdir(leased_fd) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = child.spawn().unwrap();
        use std::io::{BufRead, BufReader, Read, Write};
        use std::os::unix::fs::MetadataExt;
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut ready = String::new();
        stdout.read_line(&mut ready).unwrap();
        assert_eq!(ready, "ready\n");
        let named = std::fs::metadata(&checkout).unwrap();
        let held = leased.metadata().unwrap();
        assert_eq!((named.dev(), named.ino()), (held.dev(), held.ino()));
        // A same-UID process outside the sandbox changes the path after the
        // pre- and post-spawn identity checks. The sandboxed child cannot make
        // this change itself, but an owner-only directory does not exclude it.
        std::fs::rename(&checkout, root.path().join("original")).unwrap();
        std::fs::create_dir(&checkout).unwrap();
        std::fs::hard_link(&secret, checkout.join("exposed")).unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"continue\n")
            .unwrap();
        let mut output = Vec::new();
        stdout.read_to_end(&mut output).unwrap();
        assert!(child.wait().unwrap().success());
        assert_eq!(output, b"host credential canary");
    }

    #[test]
    fn offline_profile_denies_parent_symlink_and_network_access() {
        let root = tempfile::tempdir().unwrap();
        let checkout = root.path().join("checkout");
        std::fs::create_dir(&checkout).unwrap();
        std::fs::write(root.path().join("secret"), "secret").unwrap();
        symlink(root.path().join("secret"), checkout.join("escape")).unwrap();
        let secret = std::fs::File::open(root.path().join("secret")).unwrap();
        let secret_fd = secret.as_raw_fd();
        // Model a daemon descriptor that would otherwise survive exec.
        assert_eq!(unsafe { libc::fcntl(secret_fd, libc::F_SETFD, 0) }, 0);
        let checkout = checkout.canonicalize().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let unix_listener =
            std::os::unix::net::UnixListener::bind(checkout.join("socket")).unwrap();
        unix_listener.set_nonblocking(true).unwrap();
        let mut child = Command::new("/usr/bin/sandbox-exec");
        child.env_clear().env("PATH", "/usr/bin:/bin").current_dir(&checkout)
            .arg("-D").arg(format!("CHECKOUT={}", checkout.display()))
            .args(["-p", OFFLINE_PROFILE, "/bin/sh", "-c"])
            .arg(format!("printf permitted > result; /bin/cat ../secret >/dev/null 2>&1 && exit 1; /bin/cat escape >/dev/null 2>&1 && exit 2; /usr/bin/nc -w 1 127.0.0.1 {port} >/dev/null 2>&1 && exit 3; /bin/cat /dev/fd/{secret_fd} >/dev/null 2>&1 && exit 4; printf denied > ../outside 2>/dev/null && exit 5; /usr/bin/nc -U socket </dev/null >/dev/null 2>&1 && exit 6; /bin/ln ../secret hardlink >/dev/null 2>&1 && exit 7; exit 0"));
        // This test closes the low-numbered fixture descriptor only. Its
        // capped loop does not cover higher FDs, and sysconf in pre_exec is not
        // an appropriate multithreaded production-launcher implementation.
        // A real launcher must close every unapproved descriptor safely.
        unsafe {
            child.pre_exec(|| {
                let limit = libc::sysconf(libc::_SC_OPEN_MAX).clamp(0, 65536) as i32;
                for fd in 3..limit {
                    libc::close(fd);
                }
                Ok(())
            });
        }
        let result = child.output().unwrap();
        assert!(
            result.status.success(),
            "sandbox test failed: {:?}",
            result.status
        );
        assert_eq!(
            std::fs::read(checkout.join("result")).unwrap(),
            b"permitted"
        );
        assert!(listener.accept().is_err());
        assert!(unix_listener.accept().is_err());
        assert!(!root.path().join("outside").exists());
        assert!(!checkout.join("hardlink").exists());
        assert!(listener.as_raw_fd() >= 3);
    }
}
