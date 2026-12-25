//! `ocean notify`: a desktop alert for what a hook was told. It shows the title
//! of the chat, never its text.

use std::{
    env,
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{ensure, Context};
use ocean_agent::Settings;
use ocean_core::SessionKind;
use ocean_hooks::{
    turn::{News, Outcome, TurnPayload, Waiting},
    HookCommand,
};

const MAX_TITLE: usize = 100;
/// The arguments of a hook that shows an alert.
pub(crate) const HOOK_ARGS: [&str; 1] = ["notify"];

/// The program that shows an alert.
#[cfg(target_os = "macos")]
const PROGRAM: &str = "osascript";
#[cfg(not(target_os = "macos"))]
const PROGRAM: &str = "notify-send";

/// Everything before the title and the message, which follow as arguments. A
/// title that looks like an option or a script stays text.
#[cfg(target_os = "macos")]
const ARGUMENTS: [&str; 7] = [
    "-e",
    "on run argv",
    "-e",
    "display notification (item 2 of argv) with title (item 1 of argv)",
    "-e",
    "end run",
    "--",
];
#[cfg(not(target_os = "macos"))]
const ARGUMENTS: [&str; 2] = ["--app-name=Ocean", "--"];

pub(crate) fn run() -> anyhow::Result<()> {
    let stdin = io::stdin();
    ensure!(
        !stdin.is_terminal(),
        "`ocean notify` reads what a hook is told; add it with `ocean hooks add tell-me`"
    );
    let payload: TurnPayload =
        serde_json::from_reader(stdin.lock()).context("read the hook payload from stdin")?;
    let status = Command::new(PROGRAM)
        .args(ARGUMENTS)
        .args([title(&payload.session_title), message(&payload)])
        .status()
        .with_context(|| format!("start {PROGRAM}"))?;
    ensure!(status.success(), "{PROGRAM} ended with {status}");
    Ok(())
}

/// How the terminal calls somebody who looks away from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub bell: bool,
    /// The text of a desktop alert, on one line.
    pub desktop: Option<String>,
}

/// The terminal's call for a tool that waits for a permission, as `[alerts]` in
/// `ocean.toml` says now.
///
/// One question makes one alert. A hook that runs `ocean notify` alerts for every
/// screen, so there is no call from the terminal when one hears of this question.
/// `told` is the kind of the chat and for how long its turn has run, in
/// milliseconds; it is `None` when the alert of a hook would appear on another
/// computer than the one the person sits at.
pub fn call_for_permission(
    config_dir: &Path,
    title: &str,
    told: Option<(SessionKind, u64)>,
) -> Option<Call> {
    let config = Settings::load(config_dir).config;
    let news = News::Notification {
        notification_type: Waiting::PermissionPrompt,
    };
    let speaks = |hook: &HookCommand| {
        hook.args == HOOK_ARGS && told.is_some_and(|(kind, ran_ms)| hook.wants(news, kind, ran_ms))
    };
    if config.hooks.notification.iter().any(speaks) {
        return None;
    }
    let alerts = config.alerts?;
    let desktop = alerts.desktop.then(|| match one_line(title) {
        title if title.is_empty() => "Ocean needs you".into(),
        title => format!("Ocean needs you: {title}"),
    });
    (alerts.bell || alerts.desktop).then_some(Call {
        bell: alerts.bell,
        desktop,
    })
}

/// Whether this computer can show an alert.
pub(crate) fn check() -> anyhow::Result<()> {
    ensure!(
        on_path(Path::new(PROGRAM)).is_some(),
        "this computer cannot show an alert: `{PROGRAM}` is not installed"
    );
    Ok(())
}

pub(crate) fn on_path(program: &Path) -> Option<PathBuf> {
    let folders = env::var_os("PATH")?;
    env::split_paths(&folders)
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(program))
        .find(|path| path.is_file())
}

fn title(title: &str) -> String {
    match one_line(title) {
        line if line.is_empty() => "Ocean".into(),
        line => line,
    }
}

/// One line of ordinary characters.
fn one_line(title: &str) -> String {
    let words: Vec<_> = title
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect();
    let line = words.join(" ");
    match line.char_indices().nth(MAX_TITLE) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

fn message(payload: &TurnPayload) -> String {
    let ended = match payload.news {
        News::TurnEnd { outcome } => match outcome {
            Outcome::Completed => "Finished",
            Outcome::Failed => "Failed",
            Outcome::Cancelled => "Stopped",
            Outcome::MaxTurns => "Reached its limit of rounds",
            Outcome::Repeat => "Stopped because it repeated itself",
            Outcome::Interrupted => return "Interrupted: Ocean was restarted".into(),
        },
        News::Notification { notification_type } => {
            let message = match notification_type {
                Waiting::PermissionPrompt => "Waits for your permission",
                Waiting::Question => "Waits for your answer",
                Waiting::Silent => "Has been silent for a long time",
            };
            return message.into();
        }
    };
    format!("{ended} after {}", length(payload.duration_ms))
}

fn length(ms: u64) -> String {
    match ms / 1000 {
        secs @ ..60 => format!("{secs} s"),
        secs @ ..3600 => format!("{} min", secs / 60),
        secs => format!("{} h {} min", secs / 3600, secs % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_is_one_short_line() {
        assert_eq!(title("Fix\n the \u{1b}[31mbuild\t"), "Fix the [31mbuild");
        assert_eq!(title(" \n"), "Ocean");
        let long = title(&"ü".repeat(500));
        assert_eq!(long.chars().count(), MAX_TITLE + 1);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn a_length_reads_well() {
        for (ms, text) in [
            (59_999, "59 s"),
            (60_000, "1 min"),
            (3_599_000, "59 min"),
            (3_720_000, "1 h 2 min"),
        ] {
            assert_eq!(length(ms), text);
        }
    }
}
