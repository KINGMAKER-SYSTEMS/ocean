//! Discovery and safe readiness probes for subscription-backed native CLIs.
//!
//! This module never reads CLI auth/config files. Readiness executes only the
//! provider's non-inference status/catalog command with a fixed deadline and
//! bounded output; it never sends a prompt or starts a paid model turn.
//! A probe's result is reused for [`STATUS_FRESH_FOR`] per provider,
//! executable and home, so a model catalog that asks several times per
//! request (or on every picker open) runs the CLI at most once a minute.

use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsStr,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{mpsc, Mutex, OnceLock, PoisonError},
    thread,
    time::{Duration, Instant},
};

use crate::{home_dir_with, ProviderId};

const STATUS_DEADLINE: Duration = Duration::from_secs(5);
const STATUS_OUTPUT_LIMIT: u64 = 32 * 1024;
/// How long a probe's result stands. Some CLIs reach their service to answer
/// (`grok models` takes seconds on a slow link), and the catalog asks once
/// per provider several times per request. Signing in or out through the CLI
/// shows up within this window.
const STATUS_FRESH_FOR: Duration = Duration::from_secs(60);

/// (provider, executable, HOME) -> when probed, what it said.
type StatusCache =
    Mutex<HashMap<(&'static str, PathBuf, Option<String>), (Instant, NativeCliStatus)>>;

fn status_cache() -> &'static StatusCache {
    static CACHE: OnceLock<StatusCache> = OnceLock::new();
    CACHE.get_or_init(StatusCache::default)
}

/// Non-secret native CLI readiness. Authentication remains entirely CLI-owned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeCliStatus {
    Ready,
    Unauthenticated,
    Unavailable,
}

impl NativeCliStatus {
    pub fn is_ready(self) -> bool {
        self == Self::Ready
    }
}

/// Find the native CLI executable for a supported provider using the current
/// process environment. `PATH` wins, followed by selected-home `.local/bin`.
pub fn native_cli_executable(provider: &ProviderId) -> Option<PathBuf> {
    native_cli_executable_with(provider, &std::env::vars().collect())
}

/// Run a bounded, non-inference login/readiness probe using current process env.
pub fn native_cli_status(provider: &ProviderId) -> NativeCliStatus {
    native_cli_status_with(provider, &std::env::vars().collect())
}

pub(crate) fn native_cli_executable_with(
    provider: &ProviderId,
    vars: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    let command = command_name(provider)?;
    vars.get("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(path))
        .find_map(|directory| executable_candidate(directory.join(command)))
        .or_else(|| {
            let home = home_dir_with(
                vars.get("HOME").map(OsStr::new),
                vars.get("USERPROFILE").map(OsStr::new),
            )?;
            executable_candidate(home.join(".local/bin").join(command))
        })
}

pub(crate) fn native_cli_status_with(
    provider: &ProviderId,
    vars: &BTreeMap<String, String>,
) -> NativeCliStatus {
    native_cli_status_within(provider, vars, STATUS_FRESH_FOR)
}

/// [`native_cli_status_with`], reusing a probe no older than `fresh_for`.
fn native_cli_status_within(
    provider: &ProviderId,
    vars: &BTreeMap<String, String>,
    fresh_for: Duration,
) -> NativeCliStatus {
    if !cfg!(unix) {
        return NativeCliStatus::Unavailable;
    }
    let Some(executable) = native_cli_executable_with(provider, vars) else {
        return NativeCliStatus::Unavailable;
    };
    let key_name = match provider {
        ProviderId::Grok => Some("XAI_API_KEY"),
        ProviderId::Cursor => Some("CURSOR_API_KEY"),
        _ => None,
    };
    if key_name
        .and_then(|name| vars.get(name))
        .is_some_and(|v| !v.trim().is_empty())
    {
        return NativeCliStatus::Ready;
    }
    let args: &[&str] = match provider {
        ProviderId::Grok => &["models"],
        ProviderId::Cursor => &["status"],
        ProviderId::Antigravity => &["login", "--status"],
        _ => return NativeCliStatus::Unavailable,
    };
    let key = (provider.as_str(), executable, vars.get("HOME").cloned());
    let cached = status_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .filter(|(probed_at, _)| probed_at.elapsed() < fresh_for)
        .map(|&(_, status)| status);
    if let Some(status) = cached {
        return status;
    }
    let status = probe_status(provider, &key.1, args);
    status_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(key, (Instant::now(), status));
    status
}

fn probe_status(provider: &ProviderId, executable: &Path, args: &[&str]) -> NativeCliStatus {
    let Some((success, output)) = bounded_status_output(executable, args) else {
        return NativeCliStatus::Unavailable;
    };
    let output = output.to_ascii_lowercase();
    if *provider == ProviderId::Antigravity {
        return if success && output.contains("signed in as") {
            NativeCliStatus::Ready
        } else {
            NativeCliStatus::Unauthenticated
        };
    }
    if output.contains("not authenticated") || output.contains("not logged in") {
        NativeCliStatus::Unauthenticated
    } else if success {
        NativeCliStatus::Ready
    } else {
        NativeCliStatus::Unavailable
    }
}

fn command_name(provider: &ProviderId) -> Option<&'static str> {
    match provider {
        ProviderId::Grok => Some("grok"),
        ProviderId::Cursor => Some("cursor-agent"),
        ProviderId::Antigravity => Some("agy"),
        _ => None,
    }
}

fn bounded_status_output(executable: &Path, args: &[&str]) -> Option<(bool, String)> {
    let mut command = Command::new(executable);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().ok()?;
    struct Group(u32);
    impl Drop for Group {
        fn drop(&mut self) {
            #[cfg(unix)]
            unsafe {
                libc::kill(-(self.0 as i32), libc::SIGKILL);
            }
        }
    }
    let _group = Group(child.id());
    let stdout = child.stdout.take()?;
    let stderr = child.stderr.take()?;
    let (sender, receiver) = mpsc::sync_channel(2);
    for mut pipe in [Box::new(stdout) as Box<dyn Read + Send>, Box::new(stderr)] {
        let sender = sender.clone();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe
                .by_ref()
                .take(STATUS_OUTPUT_LIMIT)
                .read_to_end(&mut bytes);
            let _ = sender.send(bytes);
        });
    }
    drop(sender);

    let started = Instant::now();
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if started.elapsed() < STATUS_DEADLINE => {
                thread::sleep(Duration::from_millis(10));
            }
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let mut bytes = Vec::new();
    for _ in 0..2 {
        let remaining = STATUS_DEADLINE.checked_sub(started.elapsed())?;
        bytes.extend(receiver.recv_timeout(remaining).ok()?);
    }
    bytes.truncate(STATUS_OUTPUT_LIMIT as usize);
    Some((success, String::from_utf8_lossy(&bytes).into_owned()))
}

fn executable_candidate(path: PathBuf) -> Option<PathBuf> {
    if is_executable(&path) {
        return Some(path);
    }
    #[cfg(windows)]
    {
        let exe = path.with_extension("exe");
        if is_executable(&exe) {
            return Some(exe);
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[cfg(unix)]
    fn script(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn path_wins_and_status_uses_only_safe_provider_command() {
        let temp = tempfile::tempdir().unwrap();
        let path_bin = temp.path().join("path-bin");
        let home_bin = temp.path().join("home/.local/bin");
        fs::create_dir_all(&path_bin).unwrap();
        fs::create_dir_all(&home_bin).unwrap();
        script(
            &path_bin.join("grok"),
            "[ \"$1\" = models ] || exit 9\necho grok-4.6",
        );
        script(&home_bin.join("grok"), "exit 9");
        let vars = BTreeMap::from([
            ("PATH".into(), path_bin.to_string_lossy().into_owned()),
            (
                "HOME".into(),
                temp.path().join("home").to_string_lossy().into_owned(),
            ),
        ]);
        assert_eq!(
            native_cli_executable_with(&ProviderId::Grok, &vars),
            Some(path_bin.join("grok"))
        );
        assert_eq!(
            native_cli_status_with(&ProviderId::Grok, &vars),
            NativeCliStatus::Ready
        );
    }

    #[cfg(unix)]
    #[test]
    fn cursor_agent_home_fallback_reports_unauthenticated_without_auth_reads() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let home_bin = home.join(".local/bin");
        fs::create_dir_all(&home_bin).unwrap();
        script(
            &home_bin.join("cursor-agent"),
            "[ \"$1\" = status ] || exit 9\necho 'Not logged in'",
        );
        fs::write(home.join("auth.json"), b"invalid and deliberately ignored").unwrap();
        let vars = BTreeMap::from([
            ("PATH".into(), String::new()),
            ("HOME".into(), home.to_string_lossy().into_owned()),
        ]);
        assert_eq!(
            native_cli_executable_with(&ProviderId::Cursor, &vars),
            Some(home_bin.join("cursor-agent"))
        );
        assert_eq!(
            native_cli_status_with(&ProviderId::Cursor, &vars),
            NativeCliStatus::Unauthenticated
        );
    }

    #[cfg(unix)]
    #[test]
    fn antigravity_status_and_catalog_require_cli_sign_in() {
        let codex_cache = tempfile::tempdir().unwrap();
        crate::TEST_CODEX_HOME.with(|home| home.replace(Some(codex_cache.path().into())));
        for (body, api_key, expected) in [
            (
                Some("echo 'sIgNeD iN aS fixture@example.invalid'"),
                false,
                NativeCliStatus::Ready,
            ),
            (
                Some("echo 'Signed in as fixture@example.invalid' >&2; exit 1"),
                false,
                NativeCliStatus::Unauthenticated,
            ),
            (Some("exit 0"), false, NativeCliStatus::Unauthenticated),
            (
                Some("echo 'Signed out'"),
                true,
                NativeCliStatus::Unauthenticated,
            ),
            (None, false, NativeCliStatus::Unavailable),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path().to_string_lossy().into_owned();
            if let Some(body) = body {
                script(
                    &temp.path().join("agy"),
                    &format!(
                        "[ \"$#\" = 2 ] && [ \"$1\" = login ] && [ \"$2\" = --status ] || exit 9\n{body}"
                    ),
                );
            }
            let mut env = crate::ProviderEnv {
                vars: BTreeMap::from([
                    ("PATH".into(), home.clone()),
                    ("HOME".into(), home),
                    ("OCEAN_MODEL".into(), "antigravity".into()),
                ]),
                ..Default::default()
            };
            if api_key {
                env.vars.insert("GEMINI_API_KEY".into(), "fixture".into());
            }
            let status = native_cli_status_with(&ProviderId::Antigravity, &env.vars);
            assert_eq!(status, expected, "{body:?}");
            let route = crate::model_routes_with_readiness(&env)
                .into_iter()
                .find(|route| route.id == "antigravity/auto")
                .unwrap();
            assert_eq!(route.ready, expected.is_ready());
            let model = crate::known_models_with_readiness(&env)
                .into_iter()
                .find(|entry| entry.model.provider == "antigravity")
                .unwrap();
            assert_eq!(model.ready, expected.is_ready());

            let config = crate::resolve_provider_config(&env).unwrap();
            let readiness = crate::provider_readiness(&config, status);
            let error = readiness.error.map(|error| error.to_string());
            assert_eq!(
                error.as_deref(),
                match expected {
                    NativeCliStatus::Ready => None,
                    NativeCliStatus::Unauthenticated =>
                        Some("native antigravity CLI is not signed in"),
                    NativeCliStatus::Unavailable =>
                        Some("native antigravity CLI executable is unavailable"),
                },
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_probe_is_reused_while_fresh() {
        let temp = tempfile::tempdir().unwrap();
        let bin = temp.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let calls = temp.path().join("calls");
        script(
            &bin.join("grok"),
            &format!("echo probed >> '{}'\necho grok-4.6", calls.display()),
        );
        let vars = BTreeMap::from([("PATH".into(), bin.to_string_lossy().into_owned())]);
        let probes = || {
            fs::read_to_string(&calls)
                .unwrap_or_default()
                .lines()
                .count()
        };

        for _ in 0..3 {
            assert_eq!(
                native_cli_status_with(&ProviderId::Grok, &vars),
                NativeCliStatus::Ready
            );
        }
        assert_eq!(probes(), 1, "one probe answers repeated asks");

        script(
            &bin.join("grok"),
            "echo 'You are not authenticated.' >&2\nexit 1",
        );
        assert_eq!(
            native_cli_status_within(&ProviderId::Grok, &vars, Duration::ZERO),
            NativeCliStatus::Unauthenticated,
            "a stale result is probed again"
        );
        assert_eq!(
            native_cli_status_with(&ProviderId::Grok, &vars),
            NativeCliStatus::Unauthenticated,
            "...and the new result is what is reused"
        );
    }

    #[cfg(unix)]
    #[test]
    fn grok_unauthenticated_and_non_executable_are_not_ready() {
        let temp = tempfile::tempdir().unwrap();
        let bin = temp.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        script(
            &bin.join("grok"),
            "echo 'You are not authenticated.' >&2\nexit 1",
        );
        fs::write(bin.join("cursor-agent"), b"fixture").unwrap();
        let vars = BTreeMap::from([("PATH".into(), bin.to_string_lossy().into_owned())]);
        assert_eq!(
            native_cli_status_with(&ProviderId::Grok, &vars),
            NativeCliStatus::Unauthenticated
        );
        assert_eq!(
            native_cli_status_with(&ProviderId::Cursor, &vars),
            NativeCliStatus::Unavailable
        );
    }
}
