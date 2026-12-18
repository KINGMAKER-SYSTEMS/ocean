//! Pure decision helpers for `/restart`.
//!
//! Refusal, daemon currency, the launcher path, and the resume argv are
//! decided here without spawning a process or touching `App::run`.
//! `daemon_is_current` is a production caller of
//! `daemon_boot::restart_daemon_prod`. The other helpers stay `#[cfg(test)]`
//! until the slash command is wired, so the non-test binary carries no dead
//! code and no `allow(dead_code)` for them.

#[cfg(test)]
use std::path::{Path, PathBuf};

#[cfg(test)]
use ocean_agent_sdk::AgentSessionId;

#[cfg(test)]
use super::resume;

/// The only refusal copy: a running turn must be stopped or awaited first.
#[cfg(test)]
const TURN_RUNNING: &str = "turn running, /stop first or wait";

/// `Some(refusal)` while a turn is active, else `None`.
#[cfg(test)]
pub(crate) fn turn_blocks_restart(turn_active: bool) -> Option<&'static str> {
    turn_active.then_some(TURN_RUNNING)
}

/// True when the running daemon and the installed `ocean` package share a
/// revision.
///
/// `running_revision` is `GET /health` `revision` (the full
/// `OCEAN_BUILD_REVISION`); `installed_version_stdout` is `ocean-daemon
/// --version` output (`ocean-daemon <short_revision>`), whose last
/// whitespace-separated field is the installed token. Current only when both
/// tokens are non-empty hex, neither is `unknown`, and either is a prefix of
/// the other. `HealthResponse.version` (`CARGO_PKG_VERSION`) is not compared.
pub(crate) fn daemon_is_current(
    running_revision: Option<&str>,
    installed_version_stdout: &str,
) -> bool {
    let Some(running) = running_revision else {
        return false;
    };
    let Some(installed) = installed_version_stdout.split_whitespace().next_back() else {
        return false;
    };
    is_revision_token(running)
        && is_revision_token(installed)
        && (running.starts_with(installed) || installed.starts_with(running))
}

/// A non-empty hex token other than the build fallback `unknown`.
fn is_revision_token(token: &str) -> bool {
    !token.is_empty() && token != "unknown" && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Locate the `ocean` launcher: the first existing file named `ocean` on
/// `path_env` (directories skipped), else `home/.local/bin/ocean` when that is
/// a file.
///
/// The path is returned unchanged. The installer's `~/.local/bin/ocean` is a
/// symlink chain to the versioned binary, so canonicalizing would pin the
/// previously selected file.
#[cfg(test)]
pub(crate) fn resolve_ocean_binary(path_env: Option<&str>, home: &Path) -> Option<PathBuf> {
    for dir in std::env::split_paths(path_env.unwrap_or("")) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join("ocean");
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        if candidate.extension().is_none() {
            let exe = candidate.with_extension("exe");
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    let local = home.join(".local/bin/ocean");
    local.is_file().then_some(local)
}

/// The resume argv for restarting into the same session and daemon.
#[cfg(test)]
pub(crate) fn restart_argv(session_id: Option<AgentSessionId>, daemon_url: &str) -> Vec<String> {
    resume::build_argv(session_id, daemon_url)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;
    use uuid::Uuid;

    use super::*;

    fn session(id: u128) -> AgentSessionId {
        AgentSessionId(Uuid::from_u128(id))
    }

    #[test]
    fn turn_blocks_restart_only_while_a_turn_is_active() {
        assert_eq!(
            turn_blocks_restart(true),
            Some("turn running, /stop first or wait")
        );
        assert_eq!(turn_blocks_restart(false), None);
    }

    #[test]
    fn daemon_is_current_accepts_full_revision_prefix_of_version_token() {
        let full = "0123456789abcdef0123456789abcdef01234567";
        assert!(daemon_is_current(Some(full), "ocean-daemon 0123456789ab\n"));
        assert!(daemon_is_current(Some(full), "ocean-daemon 0123456789ab"));
        // Either token may be the shorter prefix of the other.
        assert!(daemon_is_current(
            Some("0123456789ab"),
            "ocean-daemon 0123456789abcdef"
        ));
        assert!(daemon_is_current(
            Some(full),
            "0123456789abcdef0123456789abcdef01234567"
        ));
    }

    #[test]
    fn daemon_is_current_rejects_mismatch_unknown_and_empty() {
        let full = "0123456789abcdef0123456789abcdef01234567";
        assert!(!daemon_is_current(None, "ocean-daemon 0123456789ab"));
        assert!(!daemon_is_current(Some(full), ""));
        assert!(!daemon_is_current(Some(full), "ocean-daemon"));
        assert!(!daemon_is_current(Some(full), "ocean-daemon \n"));
        assert!(!daemon_is_current(Some(""), "ocean-daemon 0123456789ab"));
        assert!(!daemon_is_current(
            Some("unknown"),
            "ocean-daemon 0123456789ab"
        ));
        assert!(!daemon_is_current(Some(full), "ocean-daemon unknown"));
        assert!(!daemon_is_current(
            Some(full),
            "ocean-daemon fedcba9876543210fedcba98"
        ));
        assert!(!daemon_is_current(
            Some("not-a-revision"),
            "ocean-daemon 0123456789ab"
        ));
        assert!(!daemon_is_current(Some(full), "ocean-daemon 0.1.0"));
        // Same length but different is a mismatch, not a prefix match.
        assert!(!daemon_is_current(
            Some("0123456789ab"),
            "ocean-daemon 0123456789ac"
        ));
    }

    fn path_env(dirs: &[&Path]) -> String {
        std::env::join_paths(dirs)
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn resolve_ocean_binary_prefers_path_then_local_bin() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let first = root.join("first");
        let second = root.join("second");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        // A directory named `ocean` on PATH is skipped, not matched.
        fs::create_dir_all(first.join("ocean")).unwrap();
        fs::write(second.join("ocean"), "#!/bin/sh\n").unwrap();
        let home = root.join("home");
        let local_bin = home.join(".local/bin");
        fs::create_dir_all(&local_bin).unwrap();
        fs::write(local_bin.join("ocean"), "#!/bin/sh\n").unwrap();

        let env = path_env(&[&first, &second]);
        assert_eq!(
            resolve_ocean_binary(Some(&env), &home),
            Some(second.join("ocean"))
        );

        // Nothing on PATH: the installer's `~/.local/bin/ocean` wins.
        let empty = root.join("empty");
        fs::create_dir_all(&empty).unwrap();
        assert_eq!(
            resolve_ocean_binary(Some(path_env(&[&empty]).as_str()), &home),
            Some(local_bin.join("ocean"))
        );
        assert_eq!(
            resolve_ocean_binary(None, &home),
            Some(local_bin.join("ocean"))
        );

        // The path is returned unchanged, never canonicalized.
        #[cfg(unix)]
        {
            let symlink = root.join("link");
            std::os::unix::fs::symlink(&second, &symlink).unwrap();
            let via_link = symlink.join("ocean");
            assert_eq!(
                resolve_ocean_binary(Some(path_env(&[&symlink]).as_str()), &home),
                Some(via_link.clone())
            );
            assert_ne!(via_link, second.join("ocean"));
        }
    }

    #[test]
    fn resolve_ocean_binary_skips_directories_and_returns_none() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let only_dirs = root.join("dirs");
        fs::create_dir_all(only_dirs.join("ocean")).unwrap();
        let empty = root.join("empty");
        fs::create_dir_all(&empty).unwrap();
        let missing = root.join("missing");
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();

        let env = path_env(&[&only_dirs, &empty, &missing]);
        assert_eq!(resolve_ocean_binary(Some(&env), &home), None);
        assert_eq!(resolve_ocean_binary(Some(""), &home), None);
        assert_eq!(resolve_ocean_binary(None, &home), None);

        // `~/.local/bin/ocean` exists but is a directory: still `None`.
        fs::create_dir_all(home.join(".local/bin/ocean")).unwrap();
        assert_eq!(resolve_ocean_binary(None, &home), None);

        // A file later on PATH is found after the directory entries.
        let with_file = root.join("with-file");
        fs::create_dir_all(&with_file).unwrap();
        fs::write(with_file.join("ocean"), "#!/bin/sh\n").unwrap();
        assert_eq!(
            resolve_ocean_binary(Some(path_env(&[&only_dirs, &with_file]).as_str()), &home),
            Some(with_file.join("ocean"))
        );
    }

    #[test]
    fn restart_argv_matches_resume_build_argv() {
        let id = session(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);
        for (session_id, url) in [
            (None, "http://127.0.0.1:4780"),
            (Some(id), "http://127.0.0.1:4780"),
            (Some(id), "http://127.0.0.1:4780/"),
            (Some(id), "http://10.0.0.4:4780"),
            (None, "http://10.0.0.4:4780/"),
        ] {
            assert_eq!(
                restart_argv(session_id, url),
                resume::build_argv(session_id, url),
                "{session_id:?} {url}"
            );
        }
        assert_eq!(restart_argv(None, "http://127.0.0.1:4780"), vec!["ocean"]);
        assert_eq!(
            restart_argv(Some(id), "http://127.0.0.1:4780"),
            vec!["ocean", "--session", "01234567-89ab-cdef-0123-456789abcdef"]
        );
        assert_eq!(
            restart_argv(Some(id), "http://10.0.0.4:4780/"),
            vec![
                "ocean",
                "--session",
                "01234567-89ab-cdef-0123-456789abcdef",
                "--url",
                "http://10.0.0.4:4780"
            ]
        );
    }
}
