//! The programs that Ocean runs when something happens in a chat.
//!
//! This crate owns the settings of a hook, what its program reads and what it can
//! answer. Whoever calls [`run`] says when something happens and does what the
//! [`Verdict`] says. It knows no plugin and no tool server: they all adapt to this
//! one contract, which is that of Claude Code's command hooks.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{ensure, Context};
use futures::future::join_all;
use ocean_core::SessionKind;
use serde::{Deserialize, Serialize};

mod answer;
mod matching;
pub mod payload;
mod process;
mod record;

pub use answer::cut;
use payload::{EndReason, Outcome, Payload, Source, Trigger, Waiting};
pub use process::Finished;
pub use record::{Failure, HookRun, RunResult};

/// Default timeout for one hook command.
pub const DEFAULT_HOOK_TIMEOUT_SECS: u64 = 60;
/// The most a hook of a newer event than `Stop` may ask for.
const MAX_HOOK_TIMEOUT_SECS: u64 = 600;
/// The `version` of every payload. New fields do not change it.
pub const PAYLOAD_VERSION: u32 = 1;

/// Something that hooks can be run for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum HookEvent {
    /// A chat starts, or goes on after it had ended.
    SessionStart,
    /// A turn starts with what somebody wrote.
    UserPromptSubmit,
    /// A tool is about to run.
    PreToolUse,
    /// A tool has done its work.
    PostToolUse,
    /// A tool has failed.
    PostToolUseFailure,
    /// A summary is about to take the place of the older messages.
    PreCompact,
    /// A turn that went well is about to end.
    Stop,
    /// A turn is saved and its chat is free, however it ended.
    TurnEnd,
    /// A running turn needs a person.
    Notification,
    /// Nobody has used a chat for some time.
    SessionEnd,
}

impl HookEvent {
    /// The names `[[hooks.<event>]]` accepts.
    pub const ALL: [Self; 10] = [
        Self::SessionStart,
        Self::UserPromptSubmit,
        Self::PreToolUse,
        Self::PostToolUse,
        Self::PostToolUseFailure,
        Self::PreCompact,
        Self::Stop,
        Self::TurnEnd,
        Self::Notification,
        Self::SessionEnd,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionStart => "SessionStart",
            Self::UserPromptSubmit => "UserPromptSubmit",
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::PostToolUseFailure => "PostToolUseFailure",
            Self::PreCompact => "PreCompact",
            Self::Stop => "Stop",
            Self::TurnEnd => "TurnEnd",
            Self::Notification => "Notification",
            Self::SessionEnd => "SessionEnd",
        }
    }

    /// Whether a hook can keep it from happening.
    pub fn can_block(self) -> bool {
        matches!(
            self,
            Self::UserPromptSubmit | Self::PreToolUse | Self::PreCompact
        )
    }

    /// Whether nobody waits for the hook, so that its answer changes nothing.
    pub fn only_tells(self) -> bool {
        matches!(self, Self::TurnEnd | Self::Notification | Self::SessionEnd)
    }

    /// Whether output that is not JSON is for the model.
    fn takes_plain_text(self) -> bool {
        matches!(
            self,
            Self::SessionStart | Self::UserPromptSubmit | Self::PreCompact
        )
    }

    /// Whether what happened has a length that `min_secs` can be compared with.
    fn has_length(self) -> bool {
        matches!(
            self,
            Self::PostToolUse
                | Self::PostToolUseFailure
                | Self::Stop
                | Self::TurnEnd
                | Self::Notification
        )
    }
}

/// The hooks of each event, in the order of the file.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct HooksConfig(BTreeMap<HookEvent, Vec<HookCommand>>);

impl HooksConfig {
    pub fn commands_for(&self, event: HookEvent) -> &[HookCommand] {
        self.0.get(&event).map_or(&[], Vec::as_slice)
    }

    /// The hooks of an event, each with what a message calls it. A hook without a name
    /// has its place in the list, because everybody who follows the chat can read a
    /// message and the command is not for them.
    pub fn labelled(&self, event: HookEvent) -> impl Iterator<Item = (String, &HookCommand)> {
        let hooks = (1..).zip(self.commands_for(event));
        hooks.map(move |(place, hook)| {
            let place = || format!("{}#{place}", event.as_str());
            (hook.name.clone().unwrap_or_else(place), hook)
        })
    }
}

impl<const N: usize> From<[(HookEvent, Vec<HookCommand>); N]> for HooksConfig {
    fn from(hooks: [(HookEvent, Vec<HookCommand>); N]) -> Self {
        let hooks = hooks.into_iter().filter(|(_, hooks)| !hooks.is_empty());
        Self(hooks.collect())
    }
}

/// What happens to the action when its hook fails: it does not start, runs out of
/// time, ends with an error or prints what nobody can read.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum OnFailure {
    #[default]
    Continue,
    Block,
}

/// What a hook that checks tools says about the tools it does not see.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Native {
    Allow,
}

/// One entry of `[[hooks.<event>]]`.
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
    /// The tools, outcomes or types to run for. Empty means all.
    #[serde(default, rename = "match", skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<String>,
    /// The folders to run in. Empty means all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<String>,
    /// The kinds of chat to run for. Empty means all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<SessionKind>,
    /// Run only when what happened has lasted at least this long. An interrupted
    /// turn always counts as long enough, because its real length is unknown.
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
    #[serde(default, skip_serializing_if = "is_continue")]
    pub on_failure: OnFailure,
    /// Whether an outside program, whose tools no hook sees, may run a turn although
    /// this hook has to check every tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<Native>,
    /// Disabled entries stay in config but are skipped.
    #[serde(default = "default_true", skip_serializing_if = "Clone::clone")]
    pub enabled: bool,
}

impl HookCommand {
    /// Every setting of an entry.
    pub const SETTINGS: [&'static str; 12] = [
        "name",
        "command",
        "args",
        "match",
        "projects",
        "kinds",
        "min_secs",
        "env",
        "timeout_secs",
        "on_failure",
        "native",
        "enabled",
    ];

    /// `command` for every event it is configured for, without arguments.
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            name: None,
            command: command.into(),
            args: Vec::new(),
            matches: Vec::new(),
            projects: Vec::new(),
            kinds: Vec::new(),
            min_secs: 0,
            env: Vec::new(),
            timeout_secs: DEFAULT_HOOK_TIMEOUT_SECS,
            on_failure: OnFailure::Continue,
            native: None,
            enabled: true,
        }
    }

    pub fn validate(&self, event: HookEvent) -> anyhow::Result<()> {
        ensure!(
            !self.command.trim().is_empty(),
            "`command` must not be empty"
        );
        self.program()?;
        let known = match event {
            HookEvent::SessionStart => Some(Source::NAMES),
            HookEvent::PreCompact => Some(Trigger::NAMES),
            HookEvent::TurnEnd => Some(Outcome::NAMES),
            HookEvent::Notification => Some(Waiting::NAMES),
            HookEvent::SessionEnd => Some(EndReason::NAMES),
            HookEvent::PreToolUse | HookEvent::PostToolUse | HookEvent::PostToolUseFailure => None,
            HookEvent::UserPromptSubmit | HookEvent::Stop => {
                ensure!(self.matches.is_empty(), "this event has no `match`");
                None
            }
        };
        matching::check(&self.matches, known)?;
        for project in &self.projects {
            let path = home_path(project)?;
            ensure!(
                path.is_absolute(),
                "`projects` must be absolute or ~/ paths"
            );
        }
        ensure!(
            self.min_secs == 0 || event.has_length(),
            "`min_secs` is not for this event, which takes no time"
        );
        ensure!(
            self.on_failure == OnFailure::Continue || event.can_block(),
            "`on_failure` cannot be `block` here, because a hook of this event stops nothing"
        );
        ensure!(
            self.native.is_none() || event == HookEvent::PreToolUse,
            "`native` is for `PreToolUse`"
        );
        if event == HookEvent::Stop {
            ensure!(
                self.env.is_empty(),
                "`env` is not for `Stop`, which gets every variable"
            );
            return Ok(());
        }
        ensure!(
            (1..=MAX_HOOK_TIMEOUT_SECS).contains(&self.timeout_secs),
            "`timeout_secs` must be from 1 to {MAX_HOOK_TIMEOUT_SECS}"
        );
        Ok(())
    }

    /// The file to start. A path that depends on the working directory could
    /// start a file of the project.
    fn program(&self) -> anyhow::Result<PathBuf> {
        let path = home_path(&self.command)?;
        ensure!(
            path.is_absolute() || path.file_name() == Some(path.as_os_str()),
            "`command` must be an absolute path, a ~/ path or the name of a program"
        );
        Ok(path)
    }
}

/// `path` with the home folder in place of `~/`.
fn home_path(path: &str) -> anyhow::Result<PathBuf> {
    let Some(rest) = path.strip_prefix("~/") else {
        return Ok(path.into());
    };
    let home = ["HOME", "USERPROFILE"].iter().find_map(std::env::var_os);
    Ok(Path::new(&home.context("there is no home folder for `~/`")?).join(rest))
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

fn is_continue(on_failure: &OnFailure) -> bool {
    *on_failure == OnFailure::Continue
}

fn is_zero(secs: &u64) -> bool {
    *secs == 0
}

/// What the hooks of one event say together.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    /// Why the action may not happen, from the first hook in the file that says so.
    /// For `Stop` it is what the turn goes on with.
    pub block: Option<String>,
    /// Why a person has to decide about the action.
    pub ask: Option<String>,
    /// What the model should know.
    pub context: Vec<String>,
    /// What went wrong or has no effect. This can quote what a program printed, so it is
    /// for the owner; a [`HookRun`] is for everybody.
    pub reports: Vec<String>,
    /// Every hook that ran, in the order of the file.
    pub runs: Vec<HookRun>,
}

impl Verdict {
    /// Take in what came of one hook.
    fn add(&mut self, label: String, hook: &HookCommand, payload: &Payload, trial: &Trial) {
        let event = payload.news.event();
        let said = match &trial.finished {
            Ok(finished) => answer::read(hook, event, finished),
            Err(failure) => Err(failure.clone()),
        };
        let mut failure = None;
        let mut said = said.unwrap_or_else(|failed| {
            self.reports
                .push(format!("hook `{label}` failed: {failed}"));
            failure = Some(failed.what);
            answer::Said::default()
        });
        // The model takes the words of a `Stop` hook for its next task.
        let explained = |reason: String| match reason.as_str() {
            _ if event == HookEvent::Stop => reason,
            "" => format!("hook `{label}` gave no reason"),
            _ => format!("hook `{label}`: {reason}"),
        };
        let stops = said.block.take().filter(|reason| {
            // Without words there is nothing to go on with.
            event != HookEvent::Stop || !reason.is_empty()
        });
        if stops.is_some() && event == HookEvent::SessionStart {
            said.ignored.push("the chat not to start".into());
        }
        let block = match &failure {
            Some(failure) if hook.on_failure == OnFailure::Block => {
                Some(format!("hook `{label}` failed: {failure}"))
            }
            _ => stops.map(explained),
        };
        let ask = said.ask.map(explained);
        let prevents = event.can_block() || event == HookEvent::Stop;
        let result = match (&block, &ask, &failure) {
            (Some(_), ..) if prevents => RunResult::Blocked,
            (_, Some(_), _) => RunResult::Asked,
            (_, _, Some(_)) => RunResult::Failed,
            _ => RunResult::Passed,
        };
        self.block = self.block.take().or(block);
        self.ask = self.ask.take().or(ask);
        self.context.extend(said.context);
        let ignored = said.ignored.iter();
        self.reports.extend(
            ignored.map(|what| format!("hook `{label}` asks for {what}: this has no effect")),
        );
        let subject = payload.news.subjects()[0];
        self.runs.push(HookRun {
            hook: label,
            event,
            subject: (!subject.is_empty()).then(|| subject.to_owned()),
            result,
            failure,
            ignored: said.ignored,
            took_ms: u64::try_from(trial.took.as_millis()).unwrap_or(u64::MAX),
        });
    }
}

/// How the program of a hook did.
struct Trial {
    finished: Result<Finished, Failure>,
    took: Duration,
}

async fn start(hook: &HookCommand, payload: &Payload) -> Trial {
    let json = serde_json::to_vec(payload).expect("a payload has only text for keys");
    let started = Instant::now();
    let finished = process::run(hook, payload.news.event(), &payload.about.cwd, &json).await;
    Trial {
        finished,
        took: started.elapsed(),
    }
}

/// Run the hooks that are for this, side by side.
pub async fn run(config: &HooksConfig, payload: &Payload) -> Verdict {
    let mut verdict = Verdict::default();
    let hooks = config.labelled(payload.news.event());
    let runs = hooks.map(|(label, hook)| async move {
        if !hook.wants(payload).await {
            return None;
        }
        Some((label, hook, start(hook, payload).await))
    });
    for (label, hook, trial) in join_all(runs).await.into_iter().flatten() {
        verdict.add(label, hook, payload, &trial);
    }
    verdict
}

/// Run one hook for this, whatever its filters say, to see what comes of it: how its
/// program ended, if it did, and what Ocean would do.
pub async fn try_out(
    label: String,
    hook: &HookCommand,
    payload: &Payload,
) -> (Option<Finished>, Verdict) {
    let trial = start(hook, payload).await;
    let mut verdict = Verdict::default();
    verdict.add(label, hook, payload, &trial);
    (trial.finished.ok(), verdict)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(toml: &str) -> HooksConfig {
        #[derive(Deserialize)]
        struct File {
            hooks: HooksConfig,
        }
        toml::from_str::<File>(toml).unwrap().hooks
    }

    #[test]
    fn an_event_has_the_name_of_its_list() {
        for event in HookEvent::ALL {
            let name = event.as_str();
            assert_eq!(serde_json::to_value(event).unwrap(), name);
            let hooks = read(&format!("[[hooks.{name}]]\ncommand = 'node'\n"));
            assert_eq!(hooks.commands_for(event), [HookCommand::new("node")]);
            for other in HookEvent::ALL {
                assert_eq!(hooks.commands_for(other).len(), usize::from(other == event));
            }
        }
        assert_eq!(read("[hooks]\n"), HooksConfig::default());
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
    fn a_match_that_could_never_fit_is_refused() {
        let matching = |name: &str| HookCommand {
            matches: vec![name.into()],
            ..HookCommand::new("node")
        };
        for (event, good, bad) in [
            (HookEvent::SessionStart, "startup|resume", "startup|fork"),
            (HookEvent::PreCompact, "*", "auto"),
            (HookEvent::PreToolUse, "Bash", "(Bash"),
            (
                HookEvent::PostToolUse,
                "mcp__.*__write.*",
                "Edit(?!Notebook)",
            ),
            (HookEvent::TurnEnd, "max_turns", "silent"),
            (HookEvent::Notification, "^silent$", "^max"),
            (HookEvent::SessionEnd, "other", "logout"),
        ] {
            matching(good).validate(event).unwrap();
            let error = matching(bad).validate(event).unwrap_err().to_string();
            assert!(error.contains("`match`"), "{error}");
        }
        for event in [HookEvent::Stop, HookEvent::UserPromptSubmit] {
            assert!(matching("Bash").validate(event).is_err());
        }
    }

    #[test]
    fn a_setting_that_means_nothing_for_the_event_is_refused() {
        type Set = fn(&mut HookCommand);
        let cases: [(Set, &[HookEvent]); 4] = [
            (
                |hook| hook.min_secs = 1,
                &[
                    HookEvent::PostToolUse,
                    HookEvent::PostToolUseFailure,
                    HookEvent::Stop,
                    HookEvent::TurnEnd,
                    HookEvent::Notification,
                ],
            ),
            (
                |hook| hook.on_failure = OnFailure::Block,
                &[
                    HookEvent::UserPromptSubmit,
                    HookEvent::PreToolUse,
                    HookEvent::PreCompact,
                ],
            ),
            (
                |hook| hook.native = Some(Native::Allow),
                &[HookEvent::PreToolUse],
            ),
            (|hook| hook.timeout_secs = 1800, &[HookEvent::Stop]),
        ];
        for (index, (set, events)) in cases.into_iter().enumerate() {
            let mut hook = HookCommand::new("node");
            set(&mut hook);
            for event in HookEvent::ALL {
                let valid = hook.validate(event).is_ok();
                assert_eq!(valid, events.contains(&event), "case {index}, {event:?}");
            }
        }
        let secret = HookCommand {
            env: vec!["TOKEN".into()],
            ..HookCommand::new("node")
        };
        assert!(secret.validate(HookEvent::Stop).is_err());
        let relative = HookCommand {
            projects: vec!["app".into()],
            ..HookCommand::new("node")
        };
        assert!(relative.validate(HookEvent::PreToolUse).is_err());
    }

    #[test]
    fn every_setting_of_an_entry_is_known() {
        let entry = serde_json::to_value(HookCommand {
            name: Some("a".into()),
            command: "a".into(),
            args: vec!["a".into()],
            matches: vec!["completed".into()],
            projects: vec!["/a".into()],
            kinds: vec![SessionKind::Chat],
            min_secs: 1,
            env: vec!["A".into()],
            timeout_secs: 5,
            on_failure: OnFailure::Block,
            native: Some(Native::Allow),
            enabled: false,
        })
        .unwrap();
        let mut written: Vec<_> = entry.as_object().unwrap().keys().collect();
        let mut known = HookCommand::SETTINGS;
        written.sort();
        known.sort();
        assert_eq!(written, known);

        let plain = serde_json::to_value(HookCommand::new("a")).unwrap();
        assert_eq!(plain, serde_json::json!({"command": "a"}));
    }
}
