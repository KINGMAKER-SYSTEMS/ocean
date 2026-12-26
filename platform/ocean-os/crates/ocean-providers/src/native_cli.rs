//! Discovery and safe readiness probes for subscription-backed native CLIs.
//!
//! This module never reads CLI auth/config files. Readiness executes only the
//! provider's non-inference status/catalog command with a fixed deadline and
//! bounded output; it never sends a prompt or starts a paid model turn.
//! A probe's result is reused for [`STATUS_FRESH_FOR`] per provider,
//! executable and home, so a model catalog that asks several times per
//! request (or on every picker open) runs the CLI at most once a minute.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ffi::OsStr,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{mpsc, Mutex, OnceLock, PoisonError},
    thread,
    time::{Duration, Instant},
};

use crate::{home_dir_with, native_cli_abilities, ProviderId, ThinkingLevel};

/// Tests wait longer: a loaded machine can take seconds to start a script.
pub(crate) const STATUS_DEADLINE: Duration = Duration::from_secs(if cfg!(test) { 60 } else { 5 });
pub(crate) const STATUS_OUTPUT_LIMIT: u64 = 32 * 1024;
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
    /// Signed in, but the provider reports its usage balance is spent (HTTP 402).
    /// Top-up is required; re-signing in does not help.
    OutOfCredit,
    /// The program did not say in time. A busy machine is one reason, so a turn
    /// tries it if nothing else can answer.
    NoAnswer,
    Unavailable,
}

impl NativeCliStatus {
    pub fn is_ready(self) -> bool {
        self == Self::Ready
    }

    /// Whether the program itself said so.
    fn is_an_answer(self) -> bool {
        !matches!(self, Self::NoAnswer | Self::Unavailable)
    }
}

/// Find the native CLI executable for a supported provider using the current
/// process environment. `PATH` wins, followed by selected-home `.local/bin`.
pub fn native_cli_executable(provider: &ProviderId) -> Option<PathBuf> {
    native_cli_executable_with(provider, &std::env::vars().collect())
}

/// Run a bounded, non-inference login/readiness probe using current process env.
pub fn native_cli_status(provider: &ProviderId) -> NativeCliStatus {
    let vars = std::env::vars().collect();
    // Every turn asks for the status first. So the program can say what it can do while
    // it is asked, and the first turn after a start knows that too.
    if let Some(executable) = native_cli_executable_with(provider, &vars) {
        native_cli_abilities(&executable);
    }
    native_cli_status_with(provider, &vars)
}

/// Discover the signed-in Antigravity CLI's model IDs and display labels.
pub fn antigravity_models(vars: &BTreeMap<String, String>) -> Vec<(String, String)> {
    let provider = ProviderId::Antigravity;
    if native_cli_status_with(&provider, vars) != NativeCliStatus::Ready {
        return Vec::new();
    }
    let Some(executable) = native_cli_executable_with(&provider, vars) else {
        return Vec::new();
    };

    type ModelsCache = Mutex<HashMap<(PathBuf, Option<String>), (Instant, Vec<(String, String)>)>>;
    static CACHE: OnceLock<ModelsCache> = OnceLock::new();
    const MODELS_FRESH_FOR: Duration = Duration::from_secs(600);
    let key = (executable, vars.get("HOME").cloned());
    let mut cache = CACHE
        .get_or_init(ModelsCache::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some((listed_at, models)) = cache.get(&key) {
        let fresh_for = if models.is_empty() {
            STATUS_FRESH_FOR
        } else {
            MODELS_FRESH_FOR
        };
        if listed_at.elapsed() < fresh_for {
            return models.clone();
        }
    }
    let models = match bounded_cli_output(&key.0, &["models"], STATUS_DEADLINE) {
        Ok((true, stdout, _)) => parse_antigravity_models(&String::from_utf8_lossy(&stdout)),
        _ => Vec::new(),
    };
    cache.insert(key, (Instant::now(), models.clone()));
    models
}

/// The model and the effort in an id of [`antigravity_models`]. `agy` lists one
/// id per effort (`gemini-4-neon-high`); an id without one is a model of its own.
pub fn split_antigravity_effort(id: &str) -> Option<(&str, ThinkingLevel)> {
    let (model, effort) = id.rsplit_once('-')?;
    let effort = ThinkingLevel::from_name(effort)?;
    (ThinkingLevel::Low..=ThinkingLevel::Xhigh)
        .contains(&effort)
        .then_some((model, effort))
}

fn parse_antigravity_models(output: &str) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    output
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let (id, label) = split_model_row(line);
            let (prefix, suffix) = id.split_once('-')?;
            let id_char = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_');
            if id.starts_with("gpt-oss-")
                || !prefix
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                || !prefix.bytes().all(id_char)
                || !suffix.bytes().all(|byte| id_char(byte) || byte == b'-')
                || !seen.insert(id)
            {
                return None;
            }
            Some((
                id.to_owned(),
                if label.is_empty() { id } else { label }.to_owned(),
            ))
        })
        .take(100)
        .collect()
}

/// Split one `agy models` row into its id and label, both trimmed. `agy` 1.5.29
/// separates them with a single TAB; only a row without one falls back to the
/// first run of two or more spaces.
fn split_model_row(line: &str) -> (&str, &str) {
    let (id, label) = match line.split_once('\t') {
        Some(parts) => parts,
        None => match line.find("  ") {
            Some(index) => (&line[..index], &line[index..]),
            None => (line, ""),
        },
    };
    (id.trim(), label.trim())
}

/// [`native_cli_executable`] with the variables of another environment.
pub fn native_cli_executable_with(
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
    native_cli_status_within(provider, vars, STATUS_FRESH_FOR, STATUS_DEADLINE)
}

/// [`native_cli_status_with`], reusing a probe no older than `fresh_for`, and
/// waiting for a new one until `deadline`.
fn native_cli_status_within(
    provider: &ProviderId,
    vars: &BTreeMap<String, String>,
    fresh_for: Duration,
    deadline: Duration,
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
    let last = status_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .copied();
    if let Some((_, status)) = last.filter(|(probed_at, _)| probed_at.elapsed() < fresh_for) {
        return status;
    }
    let status = match (bounded_cli_output(&key.1, args, deadline), last) {
        (Ok(output), _) => read_status(provider, output),
        // A missed deadline says that this machine is busy, not that the login
        // is gone: what the program said before still holds.
        (Err(_), Some((_, said))) if said.is_an_answer() => said,
        (Err(Silence::CannotStart), _) => NativeCliStatus::Unavailable,
        (Err(Silence::TookTooLong), _) => NativeCliStatus::NoAnswer,
    };
    status_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(key, (Instant::now(), status));
    status
}

fn read_status(
    provider: &ProviderId,
    (success, stdout, stderr): (bool, Vec<u8>, Vec<u8>),
) -> NativeCliStatus {
    let output = format!(
        "{}\n{}",
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr)
    )
    .to_ascii_lowercase();
    if *provider == ProviderId::Antigravity {
        return if success && output.contains("signed in as") {
            NativeCliStatus::Ready
        } else {
            NativeCliStatus::Unauthenticated
        };
    }
    if output.contains("usage balance exhausted") || output.contains("status 402") {
        NativeCliStatus::OutOfCredit
    } else if output.contains("not authenticated") || output.contains("not logged in") {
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

/// Why a program said nothing.
pub(crate) enum Silence {
    CannotStart,
    TookTooLong,
}

pub(crate) fn bounded_cli_output(
    executable: &Path,
    args: &[&str],
    deadline: Duration,
) -> Result<(bool, Vec<u8>, Vec<u8>), Silence> {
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
    let mut child = command.spawn().map_err(|_| Silence::CannotStart)?;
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
    let stdout = child.stdout.take().ok_or(Silence::CannotStart)?;
    let stderr = child.stderr.take().ok_or(Silence::CannotStart)?;
    let (sender, receiver) = mpsc::sync_channel(2);
    for (index, mut pipe) in [Box::new(stdout) as Box<dyn Read + Send>, Box::new(stderr)]
        .into_iter()
        .enumerate()
    {
        let sender = sender.clone();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe
                .by_ref()
                .take(STATUS_OUTPUT_LIMIT)
                .read_to_end(&mut bytes);
            let _ = sender.send((index, bytes));
        });
    }
    drop(sender);

    let started = Instant::now();
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if started.elapsed() < deadline => {
                thread::sleep(Duration::from_millis(10));
            }
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Silence::TookTooLong);
            }
        }
    };
    let mut output = [Vec::new(), Vec::new()];
    for _ in 0..2 {
        let remaining = deadline.saturating_sub(started.elapsed());
        let received = receiver.recv_timeout(remaining);
        let (index, bytes) = received.map_err(|_| Silence::TookTooLong)?;
        output[index] = bytes;
    }
    let [stdout, mut stderr] = output;
    stderr.truncate(STATUS_OUTPUT_LIMIT as usize - stdout.len());
    Ok((success, stdout, stderr))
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
pub(crate) mod tests {
    use super::*;
    use std::fs;

    #[cfg(unix)]
    pub(crate) fn script(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    /// Serializes stub-CLI tests. A fork that runs while another test still
    /// holds a stub open for writing makes its exec fail with ETXTBSY, which
    /// the probe reads as Unavailable.
    pub(crate) fn spawn_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(unix)]
    #[test]
    fn path_wins_and_status_uses_only_safe_provider_command() {
        let _spawn = spawn_lock();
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
    fn grok_spent_balance_is_out_of_credit_not_signed_out() {
        let _spawn = spawn_lock();
        let temp = tempfile::tempdir().unwrap();
        let path_bin = temp.path().join("path-bin");
        fs::create_dir_all(&path_bin).unwrap();
        script(
            &path_bin.join("grok"),
            "[ \"$1\" = models ] || exit 9\necho 'API error (status 402 Payment Required): Grok Build usage balance exhausted' >&2\nexit 1",
        );
        let vars = BTreeMap::from([("PATH".into(), path_bin.to_string_lossy().into_owned())]);
        assert_eq!(
            native_cli_status_with(&ProviderId::Grok, &vars),
            NativeCliStatus::OutOfCredit
        );
    }

    #[cfg(unix)]
    #[test]
    fn cursor_agent_home_fallback_reports_unauthenticated_without_auth_reads() {
        let _spawn = spawn_lock();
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
        let _spawn = spawn_lock();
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
                    NativeCliStatus::NoAnswer =>
                        Some("native antigravity CLI did not say in time who is signed in"),
                    NativeCliStatus::Unauthenticated =>
                        Some("native antigravity CLI is not signed in"),
                    NativeCliStatus::Unavailable | NativeCliStatus::OutOfCredit =>
                        Some("native antigravity CLI executable is unavailable"),
                },
            );
        }
    }

    #[test]
    fn antigravity_model_rows_are_filtered_and_capped() {
        let output = r#"
Fetching models...
Please sign in to list models
--flag-like               Flag
_bad-id                   Bad prefix
bad/id-test               Bad character
gpt-oss-120b              GPT OSS
gemini-4-hydrogen-high     Gemini 4 Hydrogen (High)
gemini-4-hydrogen-medium   Gemini 4 Hydrogen (Medium)
gemini-4-neon-high         Gemini 4 Neon (High)
claude-sonnet-5-5-high     Claude Sonnet 5.5 (High)
gemini-4-neon-high         Duplicate label
model-without-label
"#;
        let expected = [
            ("gemini-4-hydrogen-high", "Gemini 4 Hydrogen (High)"),
            ("gemini-4-hydrogen-medium", "Gemini 4 Hydrogen (Medium)"),
            ("gemini-4-neon-high", "Gemini 4 Neon (High)"),
            ("claude-sonnet-5-5-high", "Claude Sonnet 5.5 (High)"),
            ("model-without-label", "model-without-label"),
        ];
        let parsed = parse_antigravity_models(output);
        assert_eq!(
            parsed,
            expected.map(|(id, label)| (id.to_owned(), label.to_owned()))
        );

        let many_models = (0..110).map(|i| format!("model-{i}")).collect::<Vec<_>>();
        let parsed = parse_antigravity_models(&many_models.join("\n"));
        assert_eq!(parsed.len(), 100);
        assert_eq!(parsed[99].0, "model-99");
    }

    #[test]
    fn antigravity_model_rows_split_on_a_tab() {
        // Real `agy models` output (agy 1.5.29, signed in to a Google AI plan):
        // one TAB between the id and the label.
        let output = "\
Fetching available models...
gemini-4-neon-high\tGemini 4 Neon (High)
gemini-4-neon-xhigh\tGemini 4 Neon (XHigh)
gemini-4-neon-medium\tGemini 4 Neon (Medium)
gemini-4-neon-low\tGemini 4 Neon (Low)
gemini-4-carbon-medium\tGemini 4 Carbon (Medium)
gemini-4-carbon-high\tGemini 4 Carbon (High)
gemini-4-carbon-low\tGemini 4 Carbon (Low)
gemini-4-hydrogen-high\tGemini 4 Hydrogen (High)
gemini-4-hydrogen-xhigh\tGemini 4 Hydrogen (XHigh)
gemini-4-hydrogen-medium\tGemini 4 Hydrogen (Medium)
gemini-4-hydrogen-low\tGemini 4 Hydrogen (Low)
gemini-pro-orchestrator-neon\tOrchestrator (Neon)
gemini-pro-orchestrator\tOrchestrator (Carbon)
gemini-pro-orchestrator-argon\tOrchestrator (Argon)
claude-opus-5-5-low\tClaude Opus 5.5 (Low)
claude-opus-5-5-medium\tClaude Opus 5.5 (Medium)
claude-opus-5-5-high\tClaude Opus 5.5 (High)
claude-sonnet-5-5-low\tClaude Sonnet 5.5 (Low)
claude-sonnet-5-5-medium\tClaude Sonnet 5.5 (Medium)
claude-sonnet-5-5-high\tClaude Sonnet 5.5 (High)
";
        let expected = [
            ("gemini-4-neon-high", "Gemini 4 Neon (High)"),
            ("gemini-4-neon-xhigh", "Gemini 4 Neon (XHigh)"),
            ("gemini-4-neon-medium", "Gemini 4 Neon (Medium)"),
            ("gemini-4-neon-low", "Gemini 4 Neon (Low)"),
            ("gemini-4-carbon-medium", "Gemini 4 Carbon (Medium)"),
            ("gemini-4-carbon-high", "Gemini 4 Carbon (High)"),
            ("gemini-4-carbon-low", "Gemini 4 Carbon (Low)"),
            ("gemini-4-hydrogen-high", "Gemini 4 Hydrogen (High)"),
            ("gemini-4-hydrogen-xhigh", "Gemini 4 Hydrogen (XHigh)"),
            ("gemini-4-hydrogen-medium", "Gemini 4 Hydrogen (Medium)"),
            ("gemini-4-hydrogen-low", "Gemini 4 Hydrogen (Low)"),
            ("gemini-pro-orchestrator-neon", "Orchestrator (Neon)"),
            ("gemini-pro-orchestrator", "Orchestrator (Carbon)"),
            ("gemini-pro-orchestrator-argon", "Orchestrator (Argon)"),
            ("claude-opus-5-5-low", "Claude Opus 5.5 (Low)"),
            ("claude-opus-5-5-medium", "Claude Opus 5.5 (Medium)"),
            ("claude-opus-5-5-high", "Claude Opus 5.5 (High)"),
            ("claude-sonnet-5-5-low", "Claude Sonnet 5.5 (Low)"),
            ("claude-sonnet-5-5-medium", "Claude Sonnet 5.5 (Medium)"),
            ("claude-sonnet-5-5-high", "Claude Sonnet 5.5 (High)"),
        ];
        assert_eq!(
            parse_antigravity_models(output),
            expected.map(|(id, label)| (id.to_owned(), label.to_owned()))
        );
        // A label is split on the first tab only; the parts are trimmed.
        assert_eq!(
            parse_antigravity_models("gemini-4-neon-high \t Gemini 4 Neon\t(High)"),
            [(
                "gemini-4-neon-high".to_owned(),
                "Gemini 4 Neon\t(High)".to_owned()
            )]
        );
        // Without a tab, the first run of two or more spaces still separates.
        assert_eq!(
            parse_antigravity_models(
                "gemini-4-neon-high     Gemini 4 Neon (High)\n\
                 gemini-pro-orchestrator\tOrchestrator (Carbon)   "
            ),
            [
                (
                    "gemini-4-neon-high".to_owned(),
                    "Gemini 4 Neon (High)".to_owned()
                ),
                (
                    "gemini-pro-orchestrator".to_owned(),
                    "Orchestrator (Carbon)".to_owned()
                ),
            ]
        );
        assert_eq!(
            split_model_row("gemini-4-neon-high Gemini"),
            ("gemini-4-neon-high Gemini", "")
        );
    }

    #[test]
    fn antigravity_parses_gemini_helium_effort_rows() {
        // The helium tier has no `-4-` in its ids; `agy` still lists one
        // TAB-separated row per effort.
        let output = "\
gemini-helium-low\tGemini Helium (Low)
gemini-helium-medium\tGemini Helium (Medium)
gemini-helium-high\tGemini Helium (High)
gemini-helium-xhigh\tGemini Helium (XHigh)
";
        let expected = [
            ("gemini-helium-low", "Gemini Helium (Low)"),
            ("gemini-helium-medium", "Gemini Helium (Medium)"),
            ("gemini-helium-high", "Gemini Helium (High)"),
            ("gemini-helium-xhigh", "Gemini Helium (XHigh)"),
        ];
        assert_eq!(
            parse_antigravity_models(output),
            expected.map(|(id, label)| (id.to_owned(), label.to_owned()))
        );
    }

    #[cfg(unix)]
    #[test]
    fn antigravity_model_listing_is_gated_and_cached() {
        let _spawn = spawn_lock();
        for (status, listing, expected) in [
            (
                "Signed in as fixture@example.invalid",
                "echo fixture-model",
                Some("fixture-model"),
            ),
            (
                "Signed in as fixture@example.invalid",
                "echo fixture-model; exit 1",
                None,
            ),
            (
                "Signed in as fixture@example.invalid",
                "echo 'Fetching models...'",
                None,
            ),
            ("Please sign in", "echo fixture-model", None),
        ] {
            let bin = tempfile::tempdir().unwrap();
            let calls = bin.path().join("calls");
            script(
                &bin.path().join("agy"),
                &format!(
                    r#"case "$*" in
    'login --status') echo '{status}' ;;
    models)
        echo called >> '{}'
        {listing} ;;
    *) exit 9 ;;
esac"#,
                    calls.display()
                ),
            );
            let vars = BTreeMap::from([("PATH".into(), bin.path().display().to_string())]);
            for _ in 0..2 {
                let listed = antigravity_models(&vars);
                assert_eq!(
                    listed,
                    expected
                        .into_iter()
                        .map(|id| (id.to_owned(), id.to_owned()))
                        .collect::<Vec<_>>()
                );
            }
            if status.starts_with("Signed in") {
                assert_eq!(fs::read_to_string(calls).unwrap(), "called\n");
            } else {
                assert!(!calls.exists());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_probe_is_reused_while_fresh() {
        let _spawn = spawn_lock();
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
            native_cli_status_within(&ProviderId::Grok, &vars, Duration::ZERO, STATUS_DEADLINE),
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
    fn a_program_that_gives_no_answer_keeps_its_last_status() {
        let _spawn = spawn_lock();
        let bin = tempfile::tempdir().unwrap();
        let grok = bin.path().join("grok");
        let vars = BTreeMap::from([("PATH".into(), bin.path().display().to_string())]);
        let probe =
            || native_cli_status_within(&ProviderId::Grok, &vars, Duration::ZERO, STATUS_DEADLINE);
        script(&grok, "");
        let starts = fs::read_to_string(&grok).unwrap();
        let cannot_start = starts.replace("/bin/sh", "/no/such/shell");
        for (program, status) in [
            (&cannot_start, NativeCliStatus::Unavailable),
            (&starts, NativeCliStatus::Ready),
            (&cannot_start, NativeCliStatus::Ready),
        ] {
            fs::write(&grok, program).unwrap();
            assert_eq!(probe(), status, "{program}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_is_slow_to_say_who_is_signed_in_is_not_missing() {
        let _spawn = spawn_lock();
        let bin = tempfile::tempdir().unwrap();
        script(&bin.path().join("grok"), "sleep 30");
        let vars = BTreeMap::from([("PATH".into(), bin.path().display().to_string())]);
        let deadline = Duration::from_millis(50);
        let status = native_cli_status_within(&ProviderId::Grok, &vars, Duration::ZERO, deadline);
        assert_eq!(status, NativeCliStatus::NoAnswer);
        assert!(!status.is_ready());

        // That was no answer to go by.
        // Without the line end, macOS would hand the file to `sh`.
        fs::write(bin.path().join("grok"), "#!/no/such/shell\n").unwrap();
        let status =
            native_cli_status_within(&ProviderId::Grok, &vars, Duration::ZERO, STATUS_DEADLINE);
        assert_eq!(status, NativeCliStatus::Unavailable);
    }

    #[cfg(unix)]
    #[test]
    fn grok_unauthenticated_and_non_executable_are_not_ready() {
        let _spawn = spawn_lock();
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

    #[test]
    fn command_name_maps_only_the_subscription_cli_providers() {
        assert_eq!(command_name(&ProviderId::Grok), Some("grok"));
        assert_eq!(command_name(&ProviderId::Cursor), Some("cursor-agent"));
        assert_eq!(command_name(&ProviderId::Antigravity), Some("agy"));
        for provider in [
            ProviderId::DeepSeek,
            ProviderId::OpenAi,
            ProviderId::OpenAiCodex,
            ProviderId::OpenAiChatGpt,
            ProviderId::Anthropic,
            ProviderId::ClaudeCode,
            ProviderId::MiniMax,
            ProviderId::Kimi,
            ProviderId::KimiCoding,
            ProviderId::Glm,
            ProviderId::Google,
            ProviderId::Xai,
            ProviderId::OpenAiCompatible,
            ProviderId::Ollama,
            ProviderId::LlamaCpp,
            ProviderId::Mesh,
            ProviderId::Fake,
        ] {
            assert_eq!(command_name(&provider), None, "{provider:?}");
        }
    }

    #[test]
    fn is_executable_and_candidate_reject_missing_paths_and_directories() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("missing");
        assert!(!is_executable(&missing));
        assert_eq!(executable_candidate(missing), None);

        let dir = temp.path().join("dir");
        fs::create_dir(&dir).unwrap();
        assert!(!is_executable(&dir));
        assert_eq!(executable_candidate(dir), None);
    }

    #[cfg(unix)]
    #[test]
    fn is_executable_and_candidate_follow_unix_file_mode() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("tool");
        fs::write(&file, "#!/bin/sh\n").unwrap();

        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!is_executable(&file));
        assert_eq!(executable_candidate(file.clone()), None);

        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(is_executable(&file));
        assert_eq!(executable_candidate(file.clone()), Some(file));
    }
}
