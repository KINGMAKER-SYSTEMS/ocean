//! Plugin-agnostic runtime hooks for Ocean.
//!
//! This crate owns the low-level hook primitive: run configured subprocesses at
//! lifecycle events and pass a stable JSON payload on stdin. A `Stop` hook can
//! answer with a decision; [`turn`] hooks are only told. It is deliberately
//! independent from any one plugin or MCP server: Stitchpad, memory systems,
//! audit loggers and notification bridges all adapt to this same contract.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{ensure, Context};
use ocean_core::SessionKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod process;
pub mod turn;

use turn::{Outcome, Waiting};

/// Default timeout for one hook command, the same as Claude Code's.
pub const DEFAULT_HOOK_TIMEOUT_SECS: u64 = 60;
/// The most a hook of a newer event than `Stop` may ask for.
const MAX_HOOK_TIMEOUT_SECS: u64 = 600;
/// The `version` of every payload. New fields do not change it.
pub const PAYLOAD_VERSION: u32 = 1;

/// A lifecycle event that hooks can subscribe to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum HookEvent {
    /// Fired after an agent turn finishes and before the turn is considered fully
    /// released back to the operator. A blocking decision can hold the foreground
    /// flow until the runtime re-enters.
    Stop,
    /// Fired after a turn is saved and released, however it ended.
    TurnEnd,
    /// Fired when a running turn needs a person.
    Notification,
}

impl HookEvent {
    /// The names `[[hooks.<event>]]` accepts.
    pub const ALL: [Self; 3] = [HookEvent::Stop, HookEvent::TurnEnd, HookEvent::Notification];

    pub fn as_str(self) -> &'static str {
        match self {
            HookEvent::Stop => "Stop",
            HookEvent::TurnEnd => "TurnEnd",
            HookEvent::Notification => "Notification",
        }
    }
}

/// TOML-facing hook section, grouped by lifecycle event.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct HooksConfig {
    #[serde(default, rename = "Stop")]
    pub stop: Vec<HookCommand>,
    #[serde(default, rename = "TurnEnd")]
    pub turn_end: Vec<HookCommand>,
    #[serde(default, rename = "Notification")]
    pub notification: Vec<HookCommand>,
}

impl HooksConfig {
    pub fn commands_for(&self, event: HookEvent) -> &[HookCommand] {
        match event {
            HookEvent::Stop => &self.stop,
            HookEvent::TurnEnd => &self.turn_end,
            HookEvent::Notification => &self.notification,
        }
    }

    pub fn count_for(&self, event: HookEvent) -> usize {
        self.commands_for(event).len()
    }
}

/// One subprocess hook command.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct HookCommand {
    /// What `ocean hooks` calls the entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// An absolute or `~/` path, or the name of a program on the `PATH`.
    pub command: String,
    /// Arguments passed to `command`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// The outcomes or notification types to run for. Empty means all.
    #[serde(default, rename = "match", skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<String>,
    /// The kinds of chat to run for. Empty means all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<SessionKind>,
    /// Run only when the turn has lasted at least this long. An interrupted turn
    /// always counts as long enough, because its real length is unknown.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub min_secs: u64,
    /// Names of variables to pass on besides the basic environment.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    /// Per-command timeout in seconds, at most 600 except for `Stop`.
    #[serde(
        default = "default_hook_timeout_secs",
        skip_serializing_if = "is_default_timeout"
    )]
    pub timeout_secs: u64,
    /// Disabled entries stay in config but are skipped.
    #[serde(default = "default_true", skip_serializing_if = "Clone::clone")]
    pub enabled: bool,
}

impl HookCommand {
    /// Every setting of an entry. `on_failure` is the reader's.
    pub const SETTINGS: [&'static str; 10] = [
        "name",
        "command",
        "args",
        "match",
        "kinds",
        "min_secs",
        "env",
        "timeout_secs",
        "enabled",
        "on_failure",
    ];

    /// `command` for every event it is configured for, without arguments.
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            name: None,
            command: command.into(),
            args: Vec::new(),
            matches: Vec::new(),
            kinds: Vec::new(),
            min_secs: 0,
            env: Vec::new(),
            timeout_secs: DEFAULT_HOOK_TIMEOUT_SECS,
            enabled: true,
        }
    }

    pub fn validate(&self, event: HookEvent) -> anyhow::Result<()> {
        ensure!(
            !self.command.trim().is_empty(),
            "`command` must not be empty"
        );
        self.program()?;
        let subjects: Vec<_> = match event {
            HookEvent::Stop => {
                ensure!(
                    self.matches.is_empty()
                        && self.kinds.is_empty()
                        && self.min_secs == 0
                        && self.env.is_empty(),
                    "`match`, `kinds`, `min_secs` and `env` are not for `Stop`"
                );
                return Ok(());
            }
            HookEvent::TurnEnd => Outcome::ALL.map(Outcome::as_str).into(),
            HookEvent::Notification => Waiting::ALL.map(Waiting::as_str).into(),
        };
        ensure!(
            self.matches
                .iter()
                .all(|name| subjects.contains(&name.as_str())),
            "unknown name in `match`, expected one of `{}`",
            subjects.join("`, `")
        );
        ensure!(
            (1..=MAX_HOOK_TIMEOUT_SECS).contains(&self.timeout_secs),
            "`timeout_secs` must be from 1 to {MAX_HOOK_TIMEOUT_SECS}"
        );
        Ok(())
    }

    /// The file to start. A path that depends on the working directory could
    /// start a file of the project.
    fn program(&self) -> anyhow::Result<PathBuf> {
        if let Some(rest) = self.command.strip_prefix("~/") {
            let home = ["HOME", "USERPROFILE"].iter().find_map(std::env::var_os);
            return Ok(Path::new(&home.context("there is no home folder for `~/`")?).join(rest));
        }
        let path = Path::new(&self.command);
        ensure!(
            path.is_absolute() || path.file_name() == Some(path.as_os_str()),
            "`command` must be an absolute path, a ~/ path or the name of a program"
        );
        Ok(path.to_owned())
    }
}

fn default_hook_timeout_secs() -> u64 {
    DEFAULT_HOOK_TIMEOUT_SECS
}

fn default_true() -> bool {
    true
}

fn is_default_timeout(secs: &u64) -> bool {
    *secs == DEFAULT_HOOK_TIMEOUT_SECS
}

fn is_zero(secs: &u64) -> bool {
    *secs == 0
}

/// Runtime context supplied to every hook.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HookContext {
    pub cwd: String,
    pub session_id: String,
    /// Extra plugin/runtime-neutral context. Hook adapters may ignore keys they do
    /// not understand; Ocean core does not attach plugin-specific semantics here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Value>,
}

impl HookContext {
    pub fn new(cwd: impl Into<String>, session_id: impl Into<String>) -> Self {
        Self {
            cwd: cwd.into(),
            session_id: session_id.into(),
            metadata: BTreeMap::new(),
        }
    }
}

/// JSON payload written to the stdin of a `Stop` hook.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HookPayload {
    pub version: u32,
    pub hook_event_name: String,
    pub cwd: String,
    pub session_id: String,
    /// Compatibility field used by local-agent Stop hook adapters to avoid
    /// recursively re-entering their own stop flow.
    pub stop_hook_active: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, Value>,
}

impl HookPayload {
    pub fn new(event: HookEvent, context: &HookContext, stop_hook_active: bool) -> Self {
        Self {
            version: PAYLOAD_VERSION,
            hook_event_name: event.as_str().to_string(),
            cwd: context.cwd.clone(),
            session_id: context.session_id.clone(),
            stop_hook_active,
            metadata: context.metadata.clone(),
        }
    }
}

/// Decision returned by a hook command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookOutcome {
    Continue,
    Block { reason: String },
}

/// Complete result of running a hook chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookRunResult {
    pub outcome: HookOutcome,
    /// Fail-open warnings from skipped/failed hook commands. Values never include
    /// secret env values from Ocean; stderr is included only from the child itself.
    pub warnings: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RawHookOutput {
    decision: Option<String>,
    reason: Option<String>,
}

/// Run every enabled command configured for one hook event.
///
/// Failure posture is fail-open: spawn errors, non-zero exit, invalid JSON, and
/// timeouts are returned as warnings and do not fail the turn. The first command
/// that prints `{"decision":"block","reason":"..."}` wins and stops the chain.
pub async fn run_hooks(
    config: &HooksConfig,
    event: HookEvent,
    context: &HookContext,
    stop_hook_active: bool,
) -> HookRunResult {
    let mut warnings = Vec::new();
    for hook in config.commands_for(event).iter().filter(|h| h.enabled) {
        match run_one_hook(hook, event, context, stop_hook_active).await {
            Ok(HookOutcome::Continue) => {}
            Ok(block @ HookOutcome::Block { .. }) => {
                return HookRunResult {
                    outcome: block,
                    warnings,
                };
            }
            Err(e) => warnings.push(format!("hook `{}` failed: {e}", hook.command)),
        }
    }
    HookRunResult {
        outcome: HookOutcome::Continue,
        warnings,
    }
}

async fn run_one_hook(
    hook: &HookCommand,
    event: HookEvent,
    context: &HookContext,
    stop_hook_active: bool,
) -> anyhow::Result<HookOutcome> {
    let payload = HookPayload::new(event, context, stop_hook_active);
    let stdout = process::run(hook, event, &context.cwd, &payload).await?;
    if stdout.is_empty() {
        return Ok(HookOutcome::Continue);
    }

    let parsed: RawHookOutput = serde_json::from_str(&stdout).with_context(|| {
        format!(
            "parse hook stdout as JSON (first 200 chars: {:?})",
            stdout.chars().take(200).collect::<String>()
        )
    })?;

    if parsed.decision.as_deref() == Some("block") {
        let reason = parsed.reason.unwrap_or_default();
        if !reason.trim().is_empty() {
            return Ok(HookOutcome::Block { reason });
        }
    }
    Ok(HookOutcome::Continue)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::{process::Command, time};

    #[test]
    fn default_hook_timeout_secs_returns_the_shared_constant() {
        assert_eq!(default_hook_timeout_secs(), DEFAULT_HOOK_TIMEOUT_SECS);
        assert!(default_hook_timeout_secs() > 0);
    }

    #[test]
    fn default_true_returns_true() {
        assert!(default_true());
    }

    #[test]
    fn hook_event_names_match_config_keys() {
        #[derive(Deserialize)]
        struct Wrapper {
            hooks: HooksConfig,
        }

        for event in HookEvent::ALL {
            let expected_key = match event {
                HookEvent::Stop => "Stop",
                HookEvent::TurnEnd => "TurnEnd",
                HookEvent::Notification => "Notification",
            };
            assert_eq!(event.as_str(), expected_key);
            assert_eq!(
                serde_json::to_value(event).unwrap(),
                serde_json::Value::String(event.as_str().to_string())
            );

            let parsed: Wrapper = toml_like_parse(&format!(
                "[hooks]\n[[hooks.{}]]\ncommand = \"node\"\n",
                event.as_str()
            ));
            assert_eq!(parsed.hooks.count_for(event), 1);
            assert_eq!(parsed.hooks.commands_for(event)[0].command, "node");

            let serialized = serde_json::to_value(&parsed.hooks).unwrap();
            let hooks_map = serialized
                .as_object()
                .expect("HooksConfig serializes as a map");
            assert!(
                hooks_map.contains_key(event.as_str()),
                "HooksConfig serialized keys {:?} missing {}",
                hooks_map.keys().collect::<Vec<_>>(),
                event.as_str()
            );
        }
    }

    #[test]
    fn commands_and_counts_are_scoped_to_event() {
        #[derive(Deserialize)]
        struct Wrapper {
            hooks: HooksConfig,
        }

        let first = HookCommand {
            args: vec!["first.mjs".into()],
            ..HookCommand::new("node")
        };
        let disabled = HookCommand {
            timeout_secs: 5,
            enabled: false,
            ..HookCommand::new("python3")
        };
        let config = HooksConfig {
            stop: vec![first.clone(), disabled.clone()],
            ..HooksConfig::default()
        };
        assert_eq!(config.count_for(HookEvent::Stop), 2);
        assert_eq!(config.commands_for(HookEvent::Stop), &[first, disabled]);

        let default_config = HooksConfig::default();
        assert_eq!(default_config.count_for(HookEvent::Stop), 0);
        assert!(default_config.commands_for(HookEvent::Stop).is_empty());

        let empty_toml: Wrapper = toml_like_parse("[hooks]\n");
        assert_eq!(empty_toml.hooks.count_for(HookEvent::Stop), 0);
        assert!(empty_toml.hooks.commands_for(HookEvent::Stop).is_empty());
    }

    #[test]
    fn a_hook_names_a_program_and_never_a_file_of_the_project() {
        let error = |command: &str| {
            let hook = HookCommand::new(command);
            hook.validate(HookEvent::Stop).unwrap_err().to_string()
        };
        for blank in ["", "  \t\n "] {
            assert!(error(blank).contains("`command` must not be empty"));
        }
        for relative in ["./tell", "bin/tell", "../tell", "..", "~other/tell"] {
            assert!(error(relative).contains("absolute path"), "{relative}");
        }
        let absolute = std::env::temp_dir().join("tell");
        for good in ["node", "~/bin/tell", absolute.to_str().unwrap()] {
            for event in HookEvent::ALL {
                HookCommand::new(good).validate(event).unwrap();
            }
        }
    }

    #[test]
    fn a_filter_that_could_never_match_is_refused() {
        let matching = |name: &str| HookCommand {
            matches: vec![name.into()],
            ..HookCommand::new("node")
        };
        for (event, good, bad) in [
            (HookEvent::TurnEnd, "max_turns", "silent"),
            (HookEvent::Notification, "silent", "max_turns"),
        ] {
            matching(good).validate(event).unwrap();
            let error = matching(bad).validate(event).unwrap_err().to_string();
            assert!(error.contains(&format!("`{good}`")), "{error}");
        }
        for hook in [
            matching("completed"),
            HookCommand {
                kinds: vec![SessionKind::Chat],
                ..HookCommand::new("node")
            },
            HookCommand {
                min_secs: 1,
                ..HookCommand::new("node")
            },
            HookCommand {
                env: vec!["TOKEN".into()],
                ..HookCommand::new("node")
            },
        ] {
            assert!(hook.validate(HookEvent::Stop).is_err(), "{hook:?}");
        }
    }

    #[test]
    fn every_setting_of_an_entry_is_known() {
        let entry = serde_json::to_value(HookCommand {
            name: Some("a".into()),
            args: vec!["a".into()],
            matches: vec!["completed".into()],
            kinds: vec![SessionKind::Chat],
            min_secs: 1,
            env: vec!["A".into()],
            timeout_secs: 5,
            enabled: false,
            ..HookCommand::new("a")
        })
        .unwrap();
        let mut written: Vec<_> = entry.as_object().unwrap().keys().collect();
        let mut known: Vec<_> = HookCommand::SETTINGS
            .into_iter()
            .filter(|name| *name != "on_failure")
            .collect();
        written.sort();
        known.sort();
        assert_eq!(written, known);

        let plain = serde_json::to_value(HookCommand::new("a")).unwrap();
        assert_eq!(plain, serde_json::json!({"command": "a"}));
    }

    #[test]
    fn parses_stop_hook_config() {
        #[derive(Deserialize)]
        struct Wrapper {
            hooks: HooksConfig,
        }

        let parsed: Wrapper = toml_like_parse(
            r#"
            [hooks]
            [[hooks.Stop]]
            command = "node"
            args = ["adapter.mjs"]

            [[hooks.Stop]]
            command = "echo"
            "#,
        );

        assert_eq!(parsed.hooks.stop.len(), 2);
        assert_eq!(parsed.hooks.stop[0].command, "node");
        assert_eq!(parsed.hooks.stop[0].args, vec!["adapter.mjs"]);
        assert_eq!(parsed.hooks.stop[0].timeout_secs, DEFAULT_HOOK_TIMEOUT_SECS);
        assert!(parsed.hooks.stop[0].enabled);

        assert_eq!(parsed.hooks.stop[1].command, "echo");
        assert!(parsed.hooks.stop[1].args.is_empty());
        assert_eq!(parsed.hooks.stop[1].timeout_secs, DEFAULT_HOOK_TIMEOUT_SECS);
        assert!(parsed.hooks.stop[1].enabled);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn hook_chain_characterizes_process_context_and_control_flow() {
        use std::sync::OnceLock;

        static ENV_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
        const ENV_KEY: &str = "OCEAN_HOOKS_PHASE0_INHERITED_ENV";

        struct EnvGuard(Option<std::ffi::OsString>);
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                if let Some(previous) = &self.0 {
                    std::env::set_var(ENV_KEY, previous);
                } else {
                    std::env::remove_var(ENV_KEY);
                }
            }
        }

        let _lock = ENV_LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        let previous = std::env::var_os(ENV_KEY);
        std::env::set_var(ENV_KEY, "inherited-hook-value");
        let _env = EnvGuard(previous);

        let dir = tempfile::tempdir().unwrap();
        let fixture = dir.path().join("hook-fixture.sh");
        let order = dir.path().join("order.txt");
        let payload = dir.path().join("payload.json");
        let observed_cwd = dir.path().join("cwd.txt");
        let observed_env = dir.path().join("env.txt");
        let disabled = dir.path().join("disabled.txt");
        let after_block = dir.path().join("after-block.txt");
        std::fs::write(
            &fixture,
            r#"#!/bin/sh
mode=$1
order=$2
case "$mode" in
  capture)
    printf '%s\n' capture >> "$order"
    pwd > "$3"
    cat > "$4"
    printf '%s' "$OCEAN_HOOKS_PHASE0_INHERITED_ENV" > "$5"
    ;;
  fail)
    cat >/dev/null
    printf '%s\n' fail >> "$order"
    printf '%s\n' 'fixture failure' >&2
    exit 7
    ;;
  block)
    cat >/dev/null
    printf '%s\n' block >> "$order"
    printf '%s' '{"decision":"block","reason":"phase zero block"}'
    ;;
  disabled|after-block)
    cat >/dev/null
    printf '%s' reached > "$3"
    ;;
esac
"#,
        )
        .unwrap();
        make_executable(&fixture);

        let command = |mode: &str, extra: Vec<String>, enabled: bool| HookCommand {
            command: fixture.to_string_lossy().into_owned(),
            args: std::iter::once(mode.to_string())
                .chain(std::iter::once(order.to_string_lossy().into_owned()))
                .chain(extra)
                .collect(),
            timeout_secs: 5,
            enabled,
            ..HookCommand::new("")
        };
        let config = HooksConfig {
            stop: vec![
                command(
                    "capture",
                    vec![
                        observed_cwd.to_string_lossy().into_owned(),
                        payload.to_string_lossy().into_owned(),
                        observed_env.to_string_lossy().into_owned(),
                    ],
                    true,
                ),
                command(
                    "disabled",
                    vec![disabled.to_string_lossy().into_owned()],
                    false,
                ),
                command("fail", vec![], true),
                command("block", vec![], true),
                command(
                    "after-block",
                    vec![after_block.to_string_lossy().into_owned()],
                    true,
                ),
            ],
            ..HooksConfig::default()
        };
        let mut context = HookContext::new(dir.path().to_string_lossy(), "ses_phase0");
        context
            .metadata
            .insert("source".to_string(), serde_json::json!("fixture"));

        let result = run_hooks(&config, HookEvent::Stop, &context, true).await;

        assert_eq!(
            result.outcome,
            HookOutcome::Block {
                reason: "phase zero block".to_string()
            }
        );
        assert_eq!(result.warnings.len(), 1);
        assert!(result.warnings[0].contains("exited with status"));
        assert!(result.warnings[0].contains("fixture failure"));
        assert_eq!(
            std::fs::read_to_string(&order).unwrap(),
            "capture\nfail\nblock\n"
        );
        assert!(!disabled.exists(), "disabled hook must not run");
        assert!(
            !after_block.exists(),
            "block must short-circuit later hooks"
        );
        assert_eq!(
            std::fs::read_to_string(&observed_cwd).unwrap().trim(),
            std::fs::canonicalize(dir.path()).unwrap().to_string_lossy()
        );
        assert_eq!(
            std::fs::read_to_string(&observed_env).unwrap(),
            "inherited-hook-value"
        );
        let observed_payload: HookPayload =
            serde_json::from_slice(&std::fs::read(&payload).unwrap()).unwrap();
        assert_eq!(
            observed_payload,
            HookPayload {
                version: 1,
                hook_event_name: "Stop".to_string(),
                cwd: dir.path().to_string_lossy().into_owned(),
                session_id: "ses_phase0".to_string(),
                stop_hook_active: true,
                metadata: BTreeMap::from([("source".to_string(), serde_json::json!("fixture"))]),
            }
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn hook_timeout_kills_and_reaps_sleeping_child() {
        assert_timed_out_hook_is_gone(false).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn hook_timeout_covers_blocked_stdin_write() {
        assert_timed_out_hook_is_gone(true).await;
    }

    #[cfg(unix)]
    async fn assert_timed_out_hook_is_gone(block_stdin: bool) {
        let dir = tempfile::tempdir().unwrap();
        let fixture = dir.path().join("sleeping-hook.sh");
        let pid_file = dir.path().join("pid");
        // Record the direct child's PID, then replace the shell with sleep so
        // cleanup does not depend on descendant/process-group semantics.
        let script = if block_stdin {
            "#!/bin/sh\necho $$ > \"$1\"\nexec sleep 30\n"
        } else {
            "#!/bin/sh\necho $$ > \"$1\"\ncat >/dev/null\nexec sleep 30\n"
        };
        std::fs::write(&fixture, script).unwrap();
        make_executable(&fixture);
        let config = HooksConfig {
            stop: vec![HookCommand {
                args: vec![pid_file.to_string_lossy().into_owned()],
                timeout_secs: 1,
                ..HookCommand::new(fixture.to_string_lossy())
            }],
            ..HooksConfig::default()
        };
        let mut context = HookContext::new(dir.path().to_string_lossy(), "ses_timeout");
        if block_stdin {
            context.metadata.insert(
                "large".to_string(),
                serde_json::json!("x".repeat(2 * 1024 * 1024)),
            );
        }

        let result = time::timeout(
            Duration::from_secs(4),
            run_hooks(&config, HookEvent::Stop, &context, false),
        )
        .await
        .expect("hook deadline must bound stdin writes and output collection");

        assert_eq!(result.outcome, HookOutcome::Continue);
        assert_eq!(result.warnings.len(), 1);
        assert!(result.warnings[0].contains("timed out after 1s"));
        let pid = std::fs::read_to_string(pid_file).unwrap();
        let probe = Command::new("kill")
            .args(["-0", pid.trim()])
            .output()
            .await
            .unwrap();
        assert!(
            !probe.status.success(),
            "timed-out hook PID {} must be killed and reaped before returning",
            pid.trim()
        );
    }

    /// Such as a test suite that decides whether the turn may end.
    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn a_stop_hook_gets_all_the_time_it_asks_for() {
        let hook = HookCommand {
            args: vec!["60".into()],
            timeout_secs: 1800,
            ..HookCommand::new("sleep")
        };
        hook.validate(HookEvent::Stop).unwrap();
        let config = HooksConfig {
            stop: vec![hook],
            ..HooksConfig::default()
        };
        let context = HookContext::new("/", "ses_long");
        let result = run_hooks(&config, HookEvent::Stop, &context, false).await;
        assert_eq!(result.warnings.len(), 1);
        assert!(result.warnings[0].contains("timed out after 1800s"));
    }

    #[tokio::test]
    async fn hook_failures_are_warnings_not_errors() {
        let dir = tempfile::tempdir().unwrap();
        let config = HooksConfig {
            stop: vec![HookCommand::new(
                dir.path().join("missing").to_string_lossy(),
            )],
            ..HooksConfig::default()
        };

        let result = run_hooks(
            &config,
            HookEvent::Stop,
            &HookContext::new(dir.path().to_string_lossy(), "ses_test"),
            false,
        )
        .await;

        assert_eq!(result.outcome, HookOutcome::Continue);
        assert_eq!(result.warnings.len(), 1);
    }

    #[cfg(unix)]
    fn make_executable(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).unwrap();
    }

    #[cfg(not(unix))]
    fn make_executable(_path: &Path) {}

    fn toml_like_parse<T: serde::de::DeserializeOwned>(text: &str) -> T {
        toml::from_str(text).unwrap()
    }
}
