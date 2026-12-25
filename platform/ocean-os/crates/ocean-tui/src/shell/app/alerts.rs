//! Calls somebody who looks away from this terminal while a tool waits for a
//! permission: with the bell and, in a terminal that can show one, an alert of the
//! desktop. `[alerts]` in `ocean.toml` switches each off.
//!
//! One question makes one alert. The terminal that started the turn calls, once,
//! and only while its window is not in front. Nobody started a turn with which Ocean woke
//! a chat, so there each terminal calls that shows the chat. The hook of `ocean hooks add
//! tell-me` takes its place wherever the hook's alert reaches the same person;
//! [`ocean_cli::call_for_permission`] decides that.

use std::path::PathBuf;

use ocean_cli::{AskingChat, Call};
use ocean_core::{PermissionId, RequestId, SessionKind};

use super::{Action, App};

/// The programs, by `TERM_PROGRAM`, whose documentation says that they show OSC 9
/// as an alert.
const SHOW_ALERTS: [&str; 4] = ["iTerm.app", "WezTerm", "WarpTerminal", "ghostty"];

pub(super) struct Alerts {
    pub(super) config_dir: PathBuf,
    /// The window is not in front. One that never says so counts as in front.
    pub(super) away: bool,
    /// Somebody sits at another computer than the one this program runs on.
    pub(super) over_ssh: bool,
    pub(super) shows_alerts: bool,
    /// What the main loop writes next.
    due: Option<String>,
}

impl Alerts {
    pub(super) fn new(config_dir: PathBuf) -> Self {
        let program = std::env::var("TERM_PROGRAM").unwrap_or_default();
        Self {
            config_dir,
            away: false,
            over_ssh: std::env::var_os("SSH_CONNECTION").is_some(),
            shows_alerts: SHOW_ALERTS.contains(&program.as_str()),
            due: None,
        }
    }

    pub(super) fn take(&mut self) -> Option<String> {
        self.due.take()
    }
}

impl App {
    /// A new question waits. The daemon knows the title of the chat, and what a
    /// hook goes by.
    pub(super) fn call_somebody(&self, permission_id: PermissionId, turn: RequestId) {
        if !self.alerts.away {
            return;
        }
        let started_here = self.started_here(turn);
        let (client, tx) = (self.client.clone(), self.actions_tx.clone());
        let config_dir = self.alerts.config_dir.clone();
        let hook_reaches_them = !self.alerts.over_ssh && client.is_on_this_computer();
        tokio::spawn(async move {
            let running = client.running().await.map(|list| list.running);
            let turn = turn.to_string();
            let mut running = running.unwrap_or_default().into_iter();
            let running = running.find(|running| running.turn == turn);
            if !started_here && !running.as_ref().is_some_and(|turn| turn.wake) {
                return;
            }
            let kind = running.as_ref().and_then(|turn| turn.kind);
            let started_ms = running.as_ref().and_then(|turn| turn.started_ms);
            let ran_ms = started_ms.map_or(0, |ms| chrono::Utc::now().timestamp_millis() - ms);
            let folder = running.as_ref().and_then(|turn| turn.folder.as_ref());
            let told = hook_reaches_them.then(|| AskingChat {
                kind: kind.unwrap_or(SessionKind::Chat),
                cwd: folder.map_or(String::new(), |folder| folder.display().to_string()),
                ran_ms: u64::try_from(ran_ms).unwrap_or_default(),
            });
            let title = running.map(|turn| turn.title).unwrap_or_default();
            let call = tokio::task::spawn_blocking(move || {
                ocean_cli::call_for_permission(&config_dir, &title, told)
            });
            if let Ok(Some(call)) = call.await {
                let _ = tx.send(Action::CallSomebody {
                    permission_id,
                    call,
                });
            }
        });
    }

    pub(super) fn ring(&mut self, permission_id: PermissionId, call: &Call) {
        // Somebody may have come back or answered in the meantime.
        if !self.alerts.away || !self.pending_permissions.contains_key(&permission_id) {
            return;
        }
        let bell = if call.bell { "\x07" } else { "" };
        let alert = call.desktop.as_ref().filter(|_| self.alerts.shows_alerts);
        let alert = alert.map_or(String::new(), |text| format!("\x1b]9;{text}\x1b\\"));
        self.alerts.due = Some(format!("{bell}{alert}"));
    }
}
