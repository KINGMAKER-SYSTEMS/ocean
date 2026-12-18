//! Ocean's terminal workbench.
//!
//! The component architecture (Elm actions, async daemon client, and focused
//! panes) is the sole TUI implementation. The former Track-0 room cockpit was
//! removed after native session resume reached parity.

mod action;
mod app;
mod client;
mod component;
mod components;
mod daemon_boot;
mod dictation;
mod diff;
mod editor;
mod errfmt;
mod event;
mod flow_panel;
mod git;
mod graph;
mod herdr;
mod highlight;
mod history;
mod installed_update;
mod kitty;
mod markdown;
mod mentions;
mod offshore;
mod panel;
mod pty;
mod rail;
// `/restart` decision helpers. `daemon_is_current` is called by
// `daemon_boot::restart_daemon_prod`. The other helpers stay `#[cfg(test)]`
// until the slash command is wired (no `allow(dead_code)` for them).
mod restart;
mod resume;
mod sessions;
mod slash;
mod spatial;
mod status;
mod theme;
mod tree;
mod tui;
mod workflow_graph;

use std::io::{self, Write};

use app::{App, CleanExit};
use client::DaemonClient;
use ocean_agent_sdk::AgentSessionId;
use ocean_core::EventEnvelope;

fn envelope_matches_session(
    envelope: &EventEnvelope,
    bound_session: Option<AgentSessionId>,
) -> bool {
    matches!(
        (envelope.session_id, bound_session),
        (Some(event_session), Some(bound)) if event_session == bound.0
    )
}

/// Entry point for the new shell. Blocks on a tokio runtime, runs the app loop,
/// and always restores the terminal on the way out.
pub fn run(
    url: &str,
    workspace_root: String,
    requested_session: Option<&str>,
    continue_latest: bool,
) -> anyhow::Result<()> {
    let requested_session = requested_session
        .map(sessions::resolve)
        .transpose()
        .map_err(anyhow::Error::msg)?;
    let mut startup_notice: Option<String> = None;
    let initial_session = if let Some(session) = requested_session {
        Some(session)
    } else if continue_latest {
        match sessions::latest_interactive(std::path::Path::new(&workspace_root)) {
            Some(session) => Some(session),
            None => {
                startup_notice = Some("no previous interactive session found".into());
                None
            }
        }
    } else {
        None
    };
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async move {
        let client = DaemonClient::new(url)?;
        let mut app = App::new(client, workspace_root);
        if let Some(session) = initial_session {
            app.resume_initial_session(session)?;
        }
        let mut terminal = tui::init()?;
        // Option+Space owns the explicit dictation toggle; hold-Space stays off
        // so ordinary Space remains ordinary typing in every terminal.
        app.set_hold_to_dictate(false);
        // The OCEAN splash: hold, then slide-and-fade. Runs before the event
        // pump spawns, so its direct crossterm polling can't race the app loop.
        crate::splash::play(&mut terminal)?;
        if let Some(notice) = startup_notice {
            app.set_notice(notice);
        }
        let exit = app.run(&mut terminal).await?;
        // `Guard` restores the primary screen on drop. A line written before
        // that drop lands on the alternate screen and vanishes with it.
        // `?` above returns before this print, and a panic never reaches it.
        drop(terminal);
        print_resume_line(&exit);
        Ok(())
    })
}

/// Print the one-line resume command after a clean exit with a bound session.
/// A start-menu quit has no session, so it prints nothing.
fn print_resume_line(exit: &CleanExit) {
    let Some(line) = resume::format_resume_line(exit.session_id, &exit.daemon_url) else {
        return;
    };
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{line}");
}
