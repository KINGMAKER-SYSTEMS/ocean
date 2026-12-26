//! What do the requests of saved chats cost with this build?
//!
//!   ocean-turn-replay draw --sessions <folder> --to <folder>
//!   ocean-turn-replay run --recordings <folder> --revision <commit> --to <file>
//!
//! `draw` copies saved chats into a private folder once, and `run` plays them, every
//! build the same ones. `ops/ocean_eval.py compare` compares two results. No model is
//! asked and no recorded tool runs. The result is quoted in public, so neither it nor
//! an error may hold a name, a path or a word of a chat.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use clap::{Parser, Subcommand};
use ocean_agent::{
    session_files,
    turn_replay::{can_play, play, Played, RecordedChat, Request},
};
use ocean_core::{SessionId, SessionKind};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// One that takes longer hangs. A long chat takes seconds, and minutes in a debug build.
const CHAT_LIMIT: Duration = Duration::from_secs(600);

#[derive(Parser)]
#[command(about = "Send recorded chats through this build and measure the requests")]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Copy some saved chats into a new private folder
    Draw {
        /// The `sessions` folder of an Ocean. It is only read.
        #[arg(long)]
        sessions: PathBuf,
        /// The new folder, outside of every repository
        #[arg(long)]
        to: PathBuf,
        /// How many chats of a person
        #[arg(long, default_value_t = 50)]
        chats: usize,
        /// How many factory jobs
        #[arg(long, default_value_t = 150)]
        jobs: usize,
    },
    /// Play the chats of such a folder
    Run {
        #[arg(long)]
        recordings: PathBuf,
        /// The commit that this program was built from
        #[arg(long)]
        revision: String,
        /// The file for the result
        #[arg(long)]
        to: PathBuf,
    },
}

fn main() -> Result<()> {
    // The message of a panic can quote the text it failed on.
    std::panic::set_hook(Box::new(|panic| {
        let line = panic.location().map_or(0, |place| place.line());
        eprintln!("ocean-turn-replay failed at line {line} of its code");
    }));
    let args = Args::parse();
    let scratch = Scratch::make()?;
    scratch.shut_the_owner_out()?;
    match args.command {
        Command::Draw {
            sessions,
            to,
            chats,
            jobs,
        } => draw(&sessions, &to, chats, jobs),
        Command::Run {
            recordings,
            revision,
            to,
        } => run(&recordings, &revision, &to, &scratch.0),
    }
}

/// A private folder that goes away with the program.
struct Scratch(PathBuf);

impl Scratch {
    /// Its name always has the same length: the requests hold the path.
    fn make() -> Result<Self> {
        let name = format!("ocean-turn-replay-{:010}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        create_private_folder(&folder).context("no temporary folder can be made")?;
        Ok(Self(folder))
    }

    /// Leave nothing of the owner in the environment: no login, setting, skill or
    /// home folder, and no path to a program. Runs before the first thread.
    fn shut_the_owner_out(&self) -> Result<()> {
        let names: Vec<OsString> = std::env::vars_os().map(|(name, _)| name).collect();
        for name in names {
            std::env::remove_var(name);
        }
        for (name, folder) in [
            ("HOME", "home"),
            ("PATH", "programs"),
            ("OCEAN_CONFIG_DIR", "settings"),
            // Without it, a Mac would be asked for the login in its keychain.
            ("CLAUDE_CONFIG_DIR", "claude"),
        ] {
            let folder = self.0.join(folder);
            std::fs::create_dir(&folder).context("no temporary folder can be made")?;
            std::env::set_var(name, folder);
        }
        // Requests with a Claude login have one more line. This one opens nothing.
        std::env::set_var("OCEAN_CLAUDE_CODE_ACCESS_TOKEN", "none");
        Ok(())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn draw(sessions: &Path, to: &Path, chats: usize, jobs: usize) -> Result<()> {
    let files = session_files(sessions).ok();
    let files = files.context("the folder of the sessions cannot be read")?;
    // By id, because a chat that moved can have an older copy.
    let mut found = HashMap::<SessionId, (i64, &'static str, PathBuf)>::new();
    let (mut unreadable, mut unplayable) = (0, 0);
    for file in files {
        let Ok(chat) = RecordedChat::read(&file) else {
            unreadable += 1;
            continue;
        };
        let kind = match chat.kind {
            SessionKind::Chat => "chat",
            SessionKind::Factory => "job",
            _ => continue,
        };
        if !chat.is_whole || chat.turns.is_empty() || !can_play(&chat) {
            unplayable += 1;
        } else if found
            .get(&chat.id)
            .is_none_or(|(updated, ..)| *updated < chat.updated_ms)
        {
            found.insert(chat.id, (chat.updated_ms, kind, file));
        }
    }
    // In the order of a hash: any part of it is a fair sample, and the same one again.
    let mut order: Vec<_> = found
        .into_iter()
        .map(|(id, (_, kind, file))| (Sha256::digest(id.to_string()), kind, file))
        .collect();
    order.sort();

    let to = std::path::absolute(to)
        .ok()
        .context("the new folder has no path")?;
    let above = to.parent().and_then(|above| above.canonicalize().ok());
    let above = above.context("the folder above the new one does not exist")?;
    ensure!(
        above
            .ancestors()
            .all(|folder| !folder.join(".git").exists()),
        "recordings are private and never go into a repository"
    );
    create_private_folder(&to).context("the new folder is there already, or cannot be made")?;
    for (kind, wanted) in [("chat", chats), ("job", jobs)] {
        let mut drawn = 0;
        for (_, _, file) in order.iter().filter(|(_, of, _)| *of == kind).take(wanted) {
            drawn += 1;
            let text = std::fs::read(file).ok().context("a session went away")?;
            let copy = to.join(format!("{kind}-{drawn:03}.json"));
            write_private(&copy, &text).context("a recording cannot be written")?;
        }
        println!("{kind}s: {drawn} of {wanted}");
    }
    println!(
        "not drawn: {unplayable} without all rows or requests of Ocean, {unreadable} unreadable"
    );
    Ok(())
}

fn run(recordings: &Path, revision: &str, to: &Path, scratch: &Path) -> Result<()> {
    let files = session_files(recordings).ok();
    let files = files.context("the folder of the recordings cannot be read")?;
    ensure!(!files.is_empty(), "the folder holds no recording");
    let runtime = tokio::runtime::Runtime::new()?;
    let mut set = Sha256::new();
    let mut cases = BTreeMap::new();
    for (number, file) in files.iter().enumerate() {
        let text = std::fs::read(file)
            .ok()
            .context("a recording cannot be read")?;
        set.update(Sha256::digest(&text));
        let folder = scratch.join(format!("{number:06}"));
        std::fs::create_dir(&folder).context("no temporary folder can be made")?;
        let played = match RecordedChat::read(file) {
            Ok(chat) => runtime
                .block_on(async { tokio::time::timeout(CHAT_LIMIT, play(chat, &folder)).await }),
            Err(_) => Ok(Err(anyhow::anyhow!("it cannot be read"))),
        };
        let case = match played {
            Ok(played) => case(played),
            Err(_) => failed("unfinished", "it took too long"),
        };
        cases.insert(name_of(file, number), case);
        let _ = std::fs::remove_dir_all(&folder);
    }
    let sum = |name: &str| {
        cases
            .values()
            .filter_map(|case| case[name].as_u64())
            .sum::<u64>()
    };
    let passed = cases.values().filter(|case| case["status"] == "passed");
    let passed = passed.count();
    let result = json!({
        "schema": 1,
        "revision": revision,
        "recordings": format!("{:x}", set.finalize()),
        "passed": passed,
        "rounds": sum("rounds"),
        "bytes": sum("bytes"),
        "cases": cases,
    });
    write_private(to, format!("{result}\n").as_bytes()).context("the result cannot be written")?;
    println!(
        "{passed} of {} chats played to their end, {} requests, {} bytes",
        cases.len(),
        result["rounds"],
        result["bytes"],
    );
    Ok(())
}

fn case(played: Result<Played>) -> Value {
    let played = match played {
        Ok(played) => played,
        // Without its causes, which can quote anything.
        Err(error) => return failed("failed", &error.to_string()),
    };
    let requests = &played.requests;
    let sum = |of: fn(&Request) -> usize| requests.iter().map(of).sum::<usize>();
    let rounds = requests.iter().map(|request| {
        [
            request.bytes,
            request.definitions,
            request.results,
            request.reused,
        ]
    });
    let mut case = json!({
        "status": "passed",
        "rounds": requests.len(),
        "bytes": sum(|request| request.bytes),
        "definitions": sum(|request| request.definitions),
        "results": sum(|request| request.results),
        "reused": sum(|request| request.reused),
        "not_called": played.not_called,
        // The same four numbers of each request.
        "requests": rounds.collect::<Vec<_>>(),
    });
    if played.not_asked > 0 {
        case["status"] = json!("failed");
        case["error"] = json!(format!("{} replies were not asked for", played.not_asked));
    }
    case
}

fn failed(status: &str, error: &str) -> Value {
    json!({"status": status, "rounds": 0, "bytes": 0, "error": error})
}

/// The name that `draw` gave the file. Any other one can say something.
fn name_of(file: &Path, number: usize) -> String {
    let stem = file.file_stem().and_then(|stem| stem.to_str());
    let is_drawn = |stem: &&str| {
        stem.split_once('-').is_some_and(|(kind, number)| {
            matches!(kind, "chat" | "job") && number.bytes().all(|byte| byte.is_ascii_digit())
        })
    };
    stem.filter(is_drawn)
        .map_or_else(|| format!("other-{number:03}"), str::to_owned)
}

fn create_private_folder(folder: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(folder)
}

fn write_private(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(file)?.write_all(bytes)
}
