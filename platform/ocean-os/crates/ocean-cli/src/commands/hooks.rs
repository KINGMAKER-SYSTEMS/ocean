//! `ocean hooks`: the hooks in `ocean.toml`, a try of one, and their last runs.
//!
//! `test` runs the hook itself, so it works without a daemon and its output goes to the
//! terminal of the owner and nowhere else.

use std::path::PathBuf;

use anyhow::{ensure, Context};
use chrono::{DateTime, Local};
use ocean_agent::{config_dir_from_env, settings_file, Hooks, NotedRun, Settings};
use ocean_core::SessionKind;
use ocean_hooks::{HookCommand, HookEvent, OnFailure, RunResult, Verdict};

use super::{hook_sample, notify};
use crate::{owner::ask, resolve_cwd, Daemon};

#[derive(Debug, clap::Subcommand)]
pub enum HooksCommand {
    /// List the hooks of ocean.toml, and what is wrong there.
    List,
    /// Add a hook that Ocean brings along.
    Add { hook: Ready },
    /// Take a hook out of the settings.
    Remove { name: String },
    /// Run a hook now for something made up, and show what Ocean would do.
    Test {
        /// Its name, or what `ocean hooks list` calls it.
        name: String,
        /// Fields for the hook to read in place of the made-up ones, such as
        /// '{"tool_input": {"command": "rm -rf build"}}'.
        #[arg(long, value_name = "JSON")]
        with: Option<String>,
    },
    /// Show the last runs, the newest at the end.
    Log,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum Ready {
    /// A desktop alert when a turn of more than a minute ends, and when a turn
    /// waits for you.
    TellMe,
}

const TELL_ME: &str = "tell-me";

pub(crate) async fn run(daemon: &Daemon<'_>, command: HooksCommand) -> anyhow::Result<()> {
    match command {
        HooksCommand::List => {
            show_list(&settings());
            Ok(())
        }
        HooksCommand::Add {
            hook: Ready::TellMe,
        } => add_tell_me(),
        HooksCommand::Remove { name } => remove(&name),
        HooksCommand::Test { name, with } => {
            let cwd = std::path::absolute(resolve_cwd(daemon.project))?;
            test(&name, with.as_deref(), &cwd.to_string_lossy()).await
        }
        HooksCommand::Log => log(daemon).await,
    }
}

/// What a daemon on this machine has in effect.
fn settings() -> Settings {
    let config_dir = config_dir_from_env();
    match ocean_providers::default_state_dir() {
        Some(state_dir) => Settings::at_next_start(&config_dir, &state_dir),
        None => Settings::load(&config_dir),
    }
}

fn show_list(settings: &Settings) {
    let mut lines = Vec::new();
    for event in HookEvent::ALL {
        for (label, hook) in settings.config.hooks.labelled(event) {
            let mut about = vec![event.as_str().to_owned()];
            if !hook.matches.is_empty() {
                about.push(format!("only {}", hook.matches.join(" or ")));
            }
            if hook.on_failure == OnFailure::Block {
                about.push("a failure stops the action".into());
            }
            if !hook.enabled {
                about.push("turned off".into());
            }
            let words = [&hook.command].into_iter().chain(&hook.args);
            lines.push((label, about.join(", "), shell_words::join(words)));
        }
    }
    let width = lines.iter().map(|(label, ..)| label.len()).max();
    let width = width.unwrap_or_default();
    for (label, about, command) in &lines {
        println!("{label:<width$}  {about}\n{:width$}  {command}", "");
    }
    if lines.is_empty() {
        println!("There are no hooks. `ocean hooks add {TELL_ME}` adds a desktop alert.");
    }
    show_problems(settings);
}

fn show_problems(settings: &Settings) {
    for problem in settings.hook_problems() {
        println!("Not in effect: {problem}");
    }
}

async fn test(name: &str, with: Option<&str>, cwd: &str) -> anyhow::Result<()> {
    let (changes, only) = hook_sample::changes(with)?;
    let settings = settings();
    let hooks = &settings.config.hooks;
    let mut found = Vec::new();
    for event in HookEvent::ALL {
        let named = hooks.labelled(event).filter(|(label, _)| label == name);
        found.extend(named.map(|(_, hook)| (event, hook)));
    }
    if found.is_empty() {
        show_problems(&settings);
    }
    ensure!(!found.is_empty(), "there is no hook `{name}` in effect");
    found.retain(|(event, _)| only.is_none_or(|only| only == *event));
    ensure!(!found.is_empty(), "`{name}` is not a hook of that event");

    let several = found.len() > 1;
    // All of them first: a field that only one event has must not let half of them run.
    let payloads = async {
        let mut payloads = Vec::new();
        for (event, hook) in found {
            let payload = hook_sample::payload(hook, event, cwd, &changes).await?;
            payloads.push((hook, payload));
        }
        anyhow::Ok(payloads)
    };
    let mut payloads = payloads.await;
    if several {
        payloads = payloads.context(
            "this is a hook of several events; name one as well, such as \
             --with '{\"hook_event_name\": \"TurnEnd\"}'",
        );
    }
    let mut failed = false;
    for (hook, payload) in payloads? {
        println!("{} gets", payload.news.event().as_str());
        show_text(&serde_json::to_string_pretty(&payload)?);
        if !hook.wants(&payload).await {
            println!(
                "In a chat it would not run for this, because of its `enabled`, `match`, \
                 `projects`, `kinds` or `min_secs`."
            );
        }
        let (finished, verdict) = ocean_hooks::try_out(name.to_owned(), hook, &payload).await;
        if let Some(finished) = finished {
            for (what, text) in [("output", finished.stdout), ("errors", finished.stderr)] {
                if !text.trim().is_empty() {
                    println!("{what}");
                    show_text(text.trim_end());
                }
            }
            println!("{}, after {} ms", finished.status, verdict.runs[0].took_ms);
        }
        for report in &verdict.reports {
            println!("{report}");
        }
        for effect in effects(&verdict) {
            println!("{effect}");
        }
        failed |= verdict.runs[0].failure.is_some();
    }
    ensure!(!failed, "the hook failed");
    Ok(())
}

fn show_text(text: &str) {
    for line in text.lines() {
        println!("  {line}");
    }
}

/// What Ocean would do now.
fn effects(verdict: &Verdict) -> Vec<String> {
    let run = &verdict.runs[0];
    let mut effects = Vec::new();
    match (&verdict.block, &verdict.ask) {
        (Some(task), _) if run.event == HookEvent::Stop => {
            effects.push(format!("The model would go on with: {task}"));
        }
        (Some(reason), _) if run.event.can_block() => {
            effects.push(format!("Ocean would stop this: {reason}"));
        }
        // It comes too late to stop anything.
        (Some(reason), _) if run.event != HookEvent::SessionStart => {
            effects.push(format!("The model would read: {reason}"));
        }
        (_, Some(reason)) => effects.push(format!("Ocean would ask a person: {reason}")),
        _ => {}
    }
    let context = verdict.context.iter();
    effects.extend(context.map(|text| format!("The model would read: {text}")));
    if effects.is_empty() {
        effects.push("Ocean would go on.".into());
    }
    effects
}

async fn log(daemon: &Daemon<'_>) -> anyhow::Result<()> {
    let url = format!("{}/v1/hooks", daemon.base);
    let found: Hooks = ask(daemon.client.get(url)).await?;
    for run in &found.runs {
        // The name of a tool can come from a tool server.
        let shown = |c: char| if c.is_control() { ' ' } else { c };
        println!("{}", line(run).chars().map(shown).collect::<String>());
    }
    if found.runs.is_empty() {
        println!("No hook has run since the daemon started.");
    }
    Ok(())
}

fn line(noted: &NotedRun) -> String {
    let run = &noted.run;
    let ended = DateTime::from_timestamp_millis(noted.at_ms).unwrap_or_default();
    let ended = ended.with_timezone(&Local).format("%m-%d %H:%M:%S");
    let subject = run.subject.as_deref().map(|it| format!(" {it}"));
    let mut said = match run.result {
        RunResult::Passed => "passed".to_owned(),
        RunResult::Asked => "asked a person".into(),
        RunResult::Blocked if run.event == HookEvent::Stop => "asked the model to go on".into(),
        RunResult::Blocked => "stopped it".into(),
        RunResult::Failed => "failed".into(),
    };
    if let Some(failure) = &run.failure {
        said += &format!(": {failure}");
    }
    if !run.ignored.is_empty() {
        said += &format!("; no effect: {}", run.ignored.join(", "));
    }
    format!(
        "{ended}  {}  {}{}  {said}  {} ms  {}",
        run.hook,
        run.event.as_str(),
        subject.unwrap_or_default(),
        run.took_ms,
        noted.session_id
    )
}

fn add_tell_me() -> anyhow::Result<()> {
    notify::check()?;
    let waiting = HookCommand {
        name: Some(TELL_ME.into()),
        args: notify::HOOK_ARGS.map(Into::into).into(),
        kinds: vec![SessionKind::Chat, SessionKind::Foreman],
        ..HookCommand::new(this_program()?)
    };
    let end = HookCommand {
        min_secs: 60,
        ..waiting.clone()
    };
    let config_dir = config_dir_from_env();
    for (event, hook) in [
        (HookEvent::TurnEnd, end),
        (HookEvent::Notification, waiting),
    ] {
        settings_file::put(&config_dir, &list(event), &hook)?;
    }
    println!(
        "Ocean now alerts you when a turn of more than a minute ends, and when one waits for you.\n\
         `ocean hooks remove {TELL_ME}` stops that. The settings are in {}",
        config_dir.join("ocean.toml").display()
    );
    Ok(())
}

fn remove(name: &str) -> anyhow::Result<()> {
    let config_dir = config_dir_from_env();
    let mut removed = false;
    for event in HookEvent::ALL {
        removed |= settings_file::remove(&config_dir, &list(event), name)?;
    }
    anyhow::ensure!(removed, "there is no hook with the name `{name}`");
    println!("`{name}` is removed.");
    Ok(())
}

fn list(event: HookEvent) -> String {
    format!("hooks.{}", event.as_str())
}

/// The path this program was started by. An update replaces the file behind it,
/// so a link is kept as it is.
fn this_program() -> anyhow::Result<String> {
    let started_as = PathBuf::from(std::env::args_os().next().unwrap_or_default());
    let path = if started_as.components().count() > 1 {
        std::path::absolute(started_as)?
    } else {
        match notify::on_path(&started_as) {
            Some(path) => path,
            None => std::env::current_exe()?,
        }
    };
    let path = path.into_os_string().into_string().ok();
    path.context("the path of this program is not valid Unicode")
}
