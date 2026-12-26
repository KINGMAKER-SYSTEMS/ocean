//! `ocean notify`: a desktop alert for what a hook was told. It shows the title
//! of the chat, never its text.

use std::{
    env,
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{bail, ensure, Context};
use ocean_agent::Settings;
use ocean_core::SessionKind;
use ocean_hooks::{
    payload::{About, News, Outcome, Payload, Waiting},
    HookEvent,
};
use tokio::task::spawn_blocking;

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
    let payload: Payload =
        serde_json::from_reader(stdin.lock()).context("read the hook payload from stdin")?;
    let status = Command::new(PROGRAM)
        .args(ARGUMENTS)
        .args([title(&payload.about.session_title), message(&payload.news)?])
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

/// The chat whose tool waits, as far as the settings of a hook ask.
#[derive(Debug, Clone)]
pub struct AskingChat {
    pub kind: SessionKind,
    pub cwd: String,
    /// For how long its turn has run.
    pub ran_ms: u64,
}

/// The terminal's call for a tool that waits for a permission, as `[alerts]` in
/// `ocean.toml` says now.
///
/// One question makes one alert. A hook that runs `ocean notify` alerts for every
/// screen, so there is no call from the terminal when one hears of this question.
/// `told` is `None` when the alert of a hook would appear on another computer than the
/// one the person sits at.
pub async fn call_for_permission(
    config_dir: PathBuf,
    title: &str,
    told: Option<AskingChat>,
) -> Option<Call> {
    let settings = spawn_blocking(move || Settings::load(&config_dir)).await;
    let config = settings.ok()?.config;
    if let Some(told) = told.map(payload_for) {
        for hook in config.hooks.commands_for(HookEvent::Notification) {
            if hook.args == HOOK_ARGS && hook.wants(&told).await {
                return None;
            }
        }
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

/// What the hooks for a question of this chat hear, without what none of them asks for.
fn payload_for(chat: AskingChat) -> Payload {
    let news = News::Notification {
        notification_type: Waiting::PermissionPrompt,
        duration_ms: chat.ran_ms,
    };
    let about = About {
        cwd: chat.cwd,
        session_id: String::new(),
        session_title: String::new(),
        turn_id: String::new(),
        client_type: None,
        kind: chat.kind,
        agent: None,
        model: String::new(),
        permission_mode: None,
    };
    Payload::new(news, about)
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

fn message(news: &News) -> anyhow::Result<String> {
    Ok(match news {
        News::TurnEnd {
            outcome,
            duration_ms,
        } => {
            let ended = match outcome {
                Outcome::Completed => "Finished",
                Outcome::Failed => "Failed",
                Outcome::Cancelled => "Stopped",
                Outcome::MaxTurns => "Reached its limit of rounds",
                Outcome::Repeat => "Stopped because it repeated itself",
                Outcome::Interrupted => return Ok("Interrupted: Ocean was restarted".into()),
            };
            format!("{ended} after {}", length(*duration_ms))
        }
        News::Notification {
            notification_type, ..
        } => match notification_type {
            Waiting::PermissionPrompt => "Waits for your permission",
            Waiting::Question => "Waits for your answer",
            Waiting::Silent => "Has been silent for a long time",
        }
        .into(),
        other => bail!("there is no alert for `{}`", other.event().as_str()),
    })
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
