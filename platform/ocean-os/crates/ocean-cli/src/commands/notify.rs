//! `ocean notify`: a desktop alert for what a hook was told. It shows the title
//! of the chat, never its text.

use std::{
    env,
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{bail, ensure, Context};
use ocean_hooks::payload::{News, Outcome, Payload, Waiting};

const MAX_TITLE: usize = 100;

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

/// One line of ordinary characters.
fn title(title: &str) -> String {
    let words: Vec<_> = title
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect();
    let line = words.join(" ");
    match line.char_indices().nth(MAX_TITLE) {
        _ if line.is_empty() => "Ocean".into(),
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
