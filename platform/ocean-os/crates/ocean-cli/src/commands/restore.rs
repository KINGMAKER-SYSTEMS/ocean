//! `ocean restore`: lists the copies of the data, unpacks one, or puts one back.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::Context;
use ocean_store::places::Places;
use ocean_store::snapshot::{
    finished, refuse_unfinished_restore, unpack, Ready, Restore, Restored,
};

use crate::ago;

#[derive(Debug, clap::Args)]
pub struct Args {
    /// The number or the name of a copy, or the path of one from a second disk.
    /// Without it the copies are listed. With it the copy is checked and unpacked
    /// into a new folder.
    copy: Option<String>,
    /// Put the copy in the place of the present data, which is moved away and not
    /// deleted. The daemon must be stopped. Without a copy this finishes a restore
    /// that was interrupted.
    #[arg(long = "use")]
    put_back: bool,
}

pub(crate) fn run(args: Args) -> anyhow::Result<()> {
    let places = places()?;
    match (args.copy, args.put_back) {
        (None, false) => list(&places),
        (Some(copy), false) => {
            let folder = unpack(&places, &copy)?;
            println!(
                "The copy is correct. It is unpacked in {}",
                folder.display()
            );
            Ok(())
        }
        (copy, true) => put_back(&places, copy.as_deref()),
    }
}

/// The Ocean that a daemon with the environment of this program would run.
pub(crate) fn places() -> anyhow::Result<Places> {
    let state = ocean_providers::default_state_dir().context("there is no state folder")?;
    Places::new(&ocean_agent::config_dir_from_env(), &state)
}

fn list(places: &Places) -> anyhow::Result<()> {
    if let Err(unfinished) = refuse_unfinished_restore(&places.copies) {
        println!("{unfinished}\n");
    }
    let copies = finished(&places.copies)?;
    if copies.is_empty() {
        println!("There is no copy in {}", places.copies.display());
        let others = others(&places.copies)?;
        if !others.is_empty() {
            println!(
                "Other config folders have copies. Set OCEAN_CONFIG_DIR to yours to see them:"
            );
        }
        for other in others {
            println!("  {}", other.display());
        }
        return Ok(());
    }
    for copy in copies {
        let name = copy.path.file_name().unwrap_or_default().to_string_lossy();
        let size = match copy.size() {
            Ok(size) => format!("{:.1} MB", size as f64 / 1e6),
            Err(_) => "its list is damaged".to_owned(),
        };
        println!("{name}  {:>14}  {size}", ago(copy.time));
    }
    println!("\n`ocean restore <number>` unpacks a copy into a new folder; with --use it takes the place of the present data.");
    Ok(())
}

/// The folders beside `copies` with the copies of other config folders.
fn others(copies: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut others = Vec::new();
    // None when nothing was ever copied.
    let folders = copies.parent().and_then(|all| all.read_dir().ok());
    for folder in folders.into_iter().flatten() {
        let folder = folder?.path();
        if folder.is_dir() && !finished(&folder)?.is_empty() {
            others.push(folder);
        }
    }
    others.sort();
    Ok(others)
}

fn put_back(places: &Places, copy: Option<&str>) -> anyhow::Result<()> {
    let restore = Restore::new(places)?;
    if refuse_unfinished_restore(&places.copies).is_err() {
        // The question was answered when this restore began.
        println!("Finishing the restore that was interrupted...");
        report(&restore.finish()?);
        return Ok(());
    }
    let copy = copy.context("name a copy: `ocean restore` lists them")?;
    println!("Checking the copy...");
    let ready = restore.prepare(copy)?;
    if !confirmed(&ready)? {
        println!("Nothing has changed.");
        return Ok(());
    }
    report(&ready.put_back()?);
    Ok(())
}

fn confirmed(ready: &Ready) -> anyhow::Result<bool> {
    println!("The copy is correct. It takes the place of:");
    for item in ready.items() {
        println!("  {}", item.path.display());
    }
    if !ready.stays.is_empty() {
        println!("Not in the copy, so it stays: {}", ready.stays.join(", "));
    }
    if !ready.unknown.is_empty() {
        println!(
            "From a newer Ocean, so it stays in the copy: {}",
            ready.unknown.join(", ")
        );
    }
    println!(
        "The present data moves to {}. Nothing is deleted.",
        ready.replaced().display()
    );
    print!("Type yes to go on: ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer.trim() == "yes")
}

fn report(restored: &Restored) {
    println!("The data is from the copy {} now.", restored.copy);
    println!("The data from before is in {}", restored.replaced.display());
    println!("A copy leaves out logins, keys, links and .git folders: if an agent, a skill or a chat misses one, take it from there.");
    println!("Start the daemon.");
}
