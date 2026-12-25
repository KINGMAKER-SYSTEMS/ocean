//! `ocean hooks`: changes the hooks in `ocean.toml`.

use std::path::PathBuf;

use anyhow::Context;
use ocean_agent::{config_dir_from_env, settings_file};
use ocean_core::SessionKind;
use ocean_hooks::{HookCommand, HookEvent};

use super::notify;

#[derive(Debug, clap::Subcommand)]
pub enum HooksCommand {
    /// Add a hook that Ocean brings along.
    Add { hook: Ready },
    /// Take a hook out of the settings.
    Remove { name: String },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum Ready {
    /// A desktop alert when a turn of more than a minute ends, and when a turn
    /// waits for you.
    TellMe,
}

const TELL_ME: &str = "tell-me";

pub(crate) fn run(command: HooksCommand) -> anyhow::Result<()> {
    match command {
        HooksCommand::Add {
            hook: Ready::TellMe,
        } => add_tell_me(),
        HooksCommand::Remove { name } => remove(&name),
    }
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
