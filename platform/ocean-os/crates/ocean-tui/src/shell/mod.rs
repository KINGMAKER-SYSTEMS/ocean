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
mod helpers;
mod herdr;
mod highlight;
mod history;
mod inspect;
mod installed_update;
mod kitty;
mod markdown;
mod mentions;
mod offshore;
mod panel;
mod pty;
mod rail;
// `/restart` decision helpers. `App` calls them, then this module `exec`s the
// installed ocean binary only after the terminal guard drops.
mod restart;
mod resume;
mod running;
mod sessions;
mod slash;
mod spatial;
mod status;
mod theme;
mod tree;
mod tui;
mod workflow_graph;

use std::io::{self, Write};

use app::{App, CleanExit, RestartPlan, RunOutcome};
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
///
/// `/restart` drops the terminal guard before `exec`, so the replacement
/// process inherits the restored terminal and `OSC7577_TOKEN`.
pub fn run(
    url: &str,
    workspace_root: String,
    requested_session: Option<&str>,
    continue_latest: bool,
) -> anyhow::Result<()> {
    let mut initial_session = requested_session
        .map(sessions::resolve)
        .transpose()
        .map_err(anyhow::Error::msg)?;
    let client = DaemonClient::new(url)?;
    let rt = tokio::runtime::Runtime::new()?;
    let mut startup_notice: Option<String> = None;
    if initial_session.is_none() && continue_latest {
        let root = std::path::Path::new(&workspace_root);
        let found = rt.block_on(sessions::discover_for_resume(&client, root, false));
        initial_session = found.sessions.into_iter().next();
        if initial_session.is_none() {
            startup_notice = Some("no previous interactive session found".into());
        }
    }
    rt.block_on(run_workbench(
        client,
        workspace_root,
        initial_session,
        startup_notice,
    ))
}

async fn run_workbench(
    client: DaemonClient,
    workspace_root: String,
    initial_session: Option<sessions::Session>,
    mut startup_notice: Option<String>,
) -> anyhow::Result<()> {
    let mut allow_exec = true;
    let mut reinit_argv: Option<Vec<String>> = None;
    loop {
        let mut app = App::new(client.clone(), workspace_root.clone());
        if let Some(session) = initial_session.clone() {
            app.resume_initial_session(session)?;
        }
        let mut terminal = match tui::init() {
            Ok(terminal) => terminal,
            Err(error) => {
                if let Some(argv) = reinit_argv.as_ref() {
                    return Err(anyhow::anyhow!("{error} {}", argv.join(" ")));
                }
                return Err(error.into());
            }
        };
        // Option+Space owns the explicit dictation toggle; hold-Space stays off
        // so ordinary Space remains ordinary typing in every terminal.
        app.set_hold_to_dictate(false);
        // The OCEAN splash: hold, then slide-and-fade. Runs before the event
        // pump spawns, so its direct crossterm polling can't race the app loop.
        crate::splash::play(&mut terminal)?;
        if let Some(notice) = startup_notice.take() {
            app.set_notice(notice);
        }
        let outcome = app.run(&mut terminal).await?;
        // `Guard` restores the primary screen on drop, before any `exec`.
        // A line written before that drop lands on the alternate screen and
        // vanishes with it. `?` above returns before this print, and a panic
        // never reaches it.
        drop(terminal);
        match outcome {
            RunOutcome::Exited(exit) => {
                print_resume_line(&exit);
                return Ok(());
            }
            RunOutcome::Restart(_) if !allow_exec => return Ok(()),
            RunOutcome::Restart(plan) => match exec_or_refuse(&plan) {
                Ok(()) => {
                    allow_exec = false;
                    reinit_argv = Some(plan.argv);
                }
                Err(argv) => return Err(anyhow::anyhow!("{}", argv.join(" "))),
            },
        }
    }
}

/// `Ok` when `exec` returned and the app should run once more. `Err` is the
/// resume argv on platforms with no process replacement.
fn exec_or_refuse(plan: &RestartPlan) -> Result<(), Vec<String>> {
    #[cfg(unix)]
    {
        let _ = exec_installed(plan);
        Ok(())
    }
    #[cfg(not(unix))]
    {
        Err(plan.argv.clone())
    }
}

/// Replace this process with the installed `ocean`. Inherits the environment,
/// including `OSC7577_TOKEN`. Returns only when `exec` fails.
#[cfg(unix)]
fn exec_installed(plan: &RestartPlan) -> std::io::Error {
    use std::os::unix::process::CommandExt;
    std::process::Command::new(&plan.binary)
        .args(&plan.argv[1..])
        .current_dir(&plan.cwd)
        .exec()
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
