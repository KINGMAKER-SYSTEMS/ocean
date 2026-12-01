//! Credential-clean public GitHub clones. The worker execution path remains disabled.
use anyhow::{bail, Result};
use std::path::Path;

/// A checkout directory, kept open so its identity cannot be swapped underneath
/// a later consumer. Future tools must use the directory handle, never reopen a path.
#[derive(Debug)]
pub struct Checkout {
    #[cfg(unix)]
    directory: std::fs::File,
}

#[cfg(unix)]
impl Checkout {
    /// Duplicate the identity-pinned directory handle for descriptor-based tools.
    pub fn try_clone_directory(&self) -> std::io::Result<std::fs::File> {
        self.directory.try_clone()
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
        .stderr(std::process::Stdio::piped())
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
    let output = command.output().await?;
    if !output.status.success() {
        bail!("git clone failed");
    }
    Ok(Checkout { directory })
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
        let _checkout = clone_with_git(&root, "job", "https://github.com/owner/repo", &fake)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(root.join("moved/proof")).unwrap(),
            b"anchored"
        );
        assert!(!root.join("job/proof").exists());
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
}
