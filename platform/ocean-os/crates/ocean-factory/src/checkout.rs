//! Credential-clean public GitHub clones. The worker execution path remains disabled.
use anyhow::{bail, Result};
use std::path::Path;

/// A checkout directory, kept open so its identity cannot be swapped underneath
/// a later consumer. Future tools must use the directory handle, never reopen a path.
#[derive(Debug)]
pub struct Checkout {
    #[cfg(unix)]
    directory: std::fs::File,
    #[cfg(unix)]
    parent: std::fs::File,
    #[cfg(unix)]
    name: std::ffi::CString,
}

#[cfg(unix)]
impl Checkout {
    /// Duplicate the identity-pinned directory handle for descriptor-based tools.
    pub fn try_clone_directory(&self) -> std::io::Result<std::fs::File> {
        self.directory.try_clone()
    }

    /// Check the job name relative to the retained parent descriptor. This is
    /// a momentary check, not authority to reopen that name: a concurrent
    /// rename can occur immediately afterwards. Consumers must keep using the
    /// pinned descriptor and need a separate launch-time confinement design.
    pub fn is_current_reservation(&self) -> std::io::Result<bool> {
        use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
        let metadata = self.directory.metadata()?;
        let mut entry = std::mem::MaybeUninit::<libc::stat>::uninit();
        let status = unsafe {
            libc::fstatat(
                self.parent.as_raw_fd(),
                self.name.as_ptr(),
                entry.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if status != 0 {
            let error = std::io::Error::last_os_error();
            return if error.kind() == std::io::ErrorKind::NotFound {
                Ok(false)
            } else {
                Err(error)
            };
        }
        let entry = unsafe { entry.assume_init() };
        Ok(entry.st_mode & libc::S_IFMT == libc::S_IFDIR
            && entry.st_dev as u64 == metadata.dev()
            && entry.st_ino as u64 == metadata.ino())
    }
}

/// Clone an operator-allowlisted public GitHub HTTPS repository. No git, shell,
/// credential or HOME configuration is inherited. The caller must enforce its
/// exact repository allowlist before invoking this function.
pub async fn clone_job(root: &Path, job_id: &str, repo_url: &str) -> Result<Checkout> {
    #[cfg(unix)]
    {
        clone_with_git(root, job_id, repo_url, Path::new("/usr/bin/git")).await
    }
    #[cfg(not(unix))]
    {
        let _ = (root, job_id, repo_url);
        bail!("confined checkout unavailable on this platform")
    }
}

#[cfg(unix)]
async fn clone_with_git(root: &Path, job_id: &str, repo_url: &str, git: &Path) -> Result<Checkout> {
    use std::{
        ffi::CString,
        fs::File,
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::{
                fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
                process::CommandExt,
            },
        },
    };
    use tokio::process::Command;

    if job_id.is_empty()
        || job_id.len() > 128
        || !job_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        bail!("invalid job id");
    }
    let repo = repo_url
        .strip_prefix("https://github.com/")
        .ok_or_else(|| anyhow::anyhow!("only public GitHub HTTPS repositories are supported"))?;
    let parts: Vec<_> = repo.split('/').collect();
    if parts.len() != 2
        || parts.iter().any(|p| {
            p.is_empty()
                || p.starts_with('.')
                || !p
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
    {
        bail!("invalid repository URL");
    }
    // Open the existing private root without following a final symlink. Every
    // mutation below is anchored to this descriptor, never a model-supplied path.
    let root_dir = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(root)?;
    let meta = root_dir.metadata()?;
    if !meta.is_dir()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.permissions().mode() & 0o777 != 0o700
    {
        bail!("checkout root must be an owner-only directory owned by the daemon user");
    }
    let name = CString::new(job_id)?;
    // mkdirat is exclusive; pre-existing directories, files, and symlinks all fail.
    if unsafe { libc::mkdirat(root_dir.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let fd = unsafe {
        libc::openat(
            root_dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let directory = unsafe { File::from_raw_fd(fd) };
    // A job directory remains reserved after failure. Never delete/reuse a
    // checkout whose process outcome may be uncertain.
    let mut command = Command::new(git);
    command
        .args([
            "-c",
            "credential.helper=",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "init.templateDir=/dev/null",
            "-c",
            "http.followRedirects=false",
            "clone",
            "--no-hardlinks",
            "--config",
            "remote.origin.pushurl=disabled://factory-worker",
            "--config",
            "core.hooksPath=/dev/null",
            "--",
            repo_url,
            ".",
        ])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/dev/null")
        .env("XDG_CONFIG_HOME", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "/usr/bin/false")
        .env("GIT_ALLOW_PROTOCOL", "https")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        // Clone diagnostics can be arbitrarily large and are not exposed by
        // this API. Discard them rather than buffering untrusted output.
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let dir_fd = directory.as_raw_fd();
    // fchdir in the child anchors git's `.` to the already-open directory,
    // including when any name is renamed or replaced during process startup.
    unsafe {
        command.as_std_mut().pre_exec(move || {
            if libc::fchdir(dir_fd) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let status = command.status().await?;
    if !status.success() {
        bail!("git clone failed");
    }
    let checkout = Checkout {
        directory,
        parent: root_dir,
        name,
    };
    if !checkout.is_current_reservation()? {
        bail!("checkout reservation changed during clone");
    }
    Ok(checkout)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    #[tokio::test]
    async fn rejects_nonprivate_root_symlinks_invalid_repos_and_duplicate_jobs() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(clone_with_git(
            &root,
            "job",
            "https://github.com/a/b",
            Path::new("/usr/bin/false")
        )
        .await
        .is_err());
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = temp.path().join("link");
        symlink(&root, &link).unwrap();
        assert!(clone_with_git(
            &link,
            "job",
            "https://github.com/a/b",
            Path::new("/usr/bin/false")
        )
        .await
        .is_err());
        for (id, url) in [
            ("../x", "https://github.com/a/b"),
            ("j", "https://github.com/a/b/extra"),
            ("j", "https://user@github.com/a/b"),
            ("j", "file:///tmp/repo"),
        ] {
            assert!(clone_with_git(&root, id, url, Path::new("/usr/bin/false"))
                .await
                .is_err());
        }
        std::fs::create_dir(root.join("reserved")).unwrap();
        assert!(clone_with_git(
            &root,
            "reserved",
            "https://github.com/a/b",
            Path::new("/usr/bin/false")
        )
        .await
        .is_err());
        symlink(temp.path(), root.join("symlink-job")).unwrap();
        assert!(clone_with_git(
            &root,
            "symlink-job",
            "https://github.com/a/b",
            Path::new("/usr/bin/false")
        )
        .await
        .is_err());
    }
    #[tokio::test]
    async fn replaced_path_does_not_redirect_the_git_child() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let fake = temp.path().join("git-swap");
        std::fs::write(&fake, "#!/bin/sh\n/bin/mv ../job ../moved\n/bin/mkdir ../job\n/usr/bin/printf anchored > proof\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            clone_with_git(&root, "job", "https://github.com/owner/repo", &fake)
                .await
                .is_err()
        );
        assert_eq!(
            std::fs::read(root.join("moved/proof")).unwrap(),
            b"anchored"
        );
        assert!(!root.join("job/proof").exists());
    }
    #[tokio::test]
    async fn reservation_detects_replacement_after_clone_without_following_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let checkout = clone_with_git(
            &root,
            "job",
            "https://github.com/owner/repo",
            Path::new("/usr/bin/true"),
        )
        .await
        .unwrap();
        assert!(checkout.is_current_reservation().unwrap());
        std::fs::rename(root.join("job"), root.join("moved")).unwrap();
        assert!(!checkout.is_current_reservation().unwrap());
        symlink(root.join("moved"), root.join("job")).unwrap();
        assert!(!checkout.is_current_reservation().unwrap());
        std::fs::remove_file(root.join("job")).unwrap();
        std::fs::create_dir(root.join("job")).unwrap();
        assert!(!checkout.is_current_reservation().unwrap());
        assert!(checkout
            .try_clone_directory()
            .unwrap()
            .metadata()
            .unwrap()
            .is_dir());
    }
    #[tokio::test]
    async fn child_gets_clean_environment_fixed_args_and_reserved_cwd() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let fake = temp.path().join("git");
        std::fs::write(
            &fake,
            "#!/bin/sh\n/usr/bin/env > environment\n/usr/bin/printf '%s\\n' \"$@\" > arguments\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _checkout = clone_with_git(&root, "job", "https://github.com/owner/repo.git", &fake)
            .await
            .unwrap();
        let env = std::fs::read_to_string(root.join("job/environment")).unwrap();
        assert!(env.contains("HOME=/dev/null"));
        assert!(env.contains("GIT_CONFIG_GLOBAL=/dev/null"));
        assert!(!env.contains("GH_TOKEN="));
        assert!(!env.contains("GITHUB_TOKEN="));
        assert!(!env.contains("SSH_AUTH_SOCK="));
        let args = std::fs::read_to_string(root.join("job/arguments")).unwrap();
        assert!(args.contains("credential.helper=\n"));
        assert!(args.contains("core.hooksPath=/dev/null\n"));
        assert!(args.contains("remote.origin.pushurl=disabled://factory-worker\n"));
        assert!(args.ends_with("--\nhttps://github.com/owner/repo.git\n.\n"));
    }

    #[tokio::test]
    async fn clone_discards_untrusted_diagnostics_without_buffering() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let fake = temp.path().join("git-noisy");
        // A pipe would cause the daemon to capture potentially unbounded data.
        std::fs::write(
            &fake,
            "#!/bin/sh\ntest -c /dev/fd/2 || exit 1\n/usr/bin/head -c 1048576 /dev/zero >&2\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(clone_with_git(&root, "job", "https://github.com/owner/repo", &fake)
            .await
            .is_ok());
    }
}
