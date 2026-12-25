//! `ocean hub`: the keys with which other machines borrow the logins of this one.
//! Works without a daemon, which reads the file for every request.

use anyhow::ensure;
use chrono::DateTime;
use ocean_agent::config_dir_from_env;
use ocean_providers::{HubKeys, LOGIN_HUB_KEY_ENV};

#[derive(Debug, clap::Subcommand)]
pub enum HubCommand {
    /// The keys of the machines that may borrow logins.
    Key {
        #[command(subcommand)]
        command: KeyCommand,
    },
}

#[derive(Debug, clap::Subcommand)]
pub enum KeyCommand {
    /// Make a key for one machine and print it. It opens the login hub and nothing else.
    New {
        /// What to call it, such as the name of the machine.
        name: String,
    },
    /// List the names of the keys.
    List,
    /// Make a key stop working.
    Remove { name: String },
}

pub(crate) fn run(command: HubCommand) -> anyhow::Result<()> {
    let HubCommand::Key { command } = command;
    let keys = HubKeys::in_config_dir(&config_dir_from_env());
    match command {
        KeyCommand::New { name } => {
            let key = keys.add(&name)?;
            println!(
                "On the other machine, set this beside OCEAN_LOGIN_HUB_URL and restart Ocean:\n\n\
                 {LOGIN_HUB_KEY_ENV}={key}\n\n\
                 A supervised Ocean reads both from ~/.config/ocean-rs/mesh.env, a file that \
                 only you may read. The key is not shown again. `ocean hub key remove <name>` \
                 takes it back."
            );
        }
        KeyCommand::List => {
            let keys = keys.list()?;
            if keys.is_empty() {
                println!("There are no keys. `ocean hub key new <name>` makes one.");
            }
            for key in keys {
                let made = DateTime::from_timestamp(key.created_at, 0).unwrap_or_default();
                println!("{}, made {}", key.name, crate::ago(made));
            }
        }
        KeyCommand::Remove { name } => {
            ensure!(
                keys.remove(&name)?,
                "there is no key with the name `{name}`"
            );
            println!("The key `{name}` no longer works.");
        }
    }
    Ok(())
}
