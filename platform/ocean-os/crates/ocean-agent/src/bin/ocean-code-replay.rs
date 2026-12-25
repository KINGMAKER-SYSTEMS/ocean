//! Would a starting pack have shown saved factory jobs the code they changed?
//!
//!   ocean-code-replay --sessions <folder> --repo <folder> --index <folder>
//!
//! Builds the pack of each job at the commit where the job started, and prints
//! counts. Neither its output nor its errors may hold a name, a path or a word of
//! a task, because the counts are published. It writes to the index folder only.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{ensure, Context, Result};
use clap::Parser;
use ocean_agent::SavedJob;
use ocean_code::{Index, Pack};

/// Below this share of packs with a file that the job changed, packs are not worth
/// their tokens.
const ENOUGH_PERCENT: usize = 60;

#[derive(Parser)]
#[command(about = "Count how often a starting pack shows what a saved job changed")]
struct Args {
    /// Folder with saved sessions, or with folders of them. It is only read.
    #[arg(long)]
    sessions: PathBuf,
    /// A checkout of a repository the jobs worked in. It is only read.
    #[arg(long, required = true)]
    repo: Vec<PathBuf>,
    /// Folder for the index that this builds
    #[arg(long)]
    index: PathBuf,
}

#[derive(Default)]
struct Counts {
    unreadable: usize,
    jobs: usize,
    without_task: usize,
    without_commit: usize,
    failed: usize,
    compared: usize,
    only_new_files: usize,
    packs: usize,
    hits: usize,
    definitions: usize,
    outlines: usize,
    tests: usize,
    related: usize,
    tokens: Vec<usize>,
    milliseconds: Vec<usize>,
}

fn main() -> Result<()> {
    // The message of a panic can quote the text it failed on.
    std::panic::set_hook(Box::new(|panic| {
        let line = panic.location().map_or(0, |place| place.line());
        eprintln!("ocean-code-replay failed at line {line} of its code");
    }));
    let args = Args::parse();
    let mut indexes = Vec::new();
    for (at, repo) in args.repo.iter().enumerate() {
        let index = Index::open(&args.index, repo).ok();
        indexes.push(index.with_context(|| format!("repository {} does not open", at + 1))?);
    }
    let files = session_files(&args.sessions).ok();
    let files = files.context("the folder of the sessions cannot be read")?;
    ensure!(!files.is_empty(), "the folder holds no session");

    let mut counts = Counts::default();
    let mut seen = HashSet::new();
    for file in &files {
        match SavedJob::read(file) {
            Ok(Some(job)) if !job.changed.is_empty() && seen.insert(job.id) => {
                counts.jobs += 1;
                counts.replay(&job, &mut indexes);
            }
            Ok(_) => {}
            Err(_) => counts.unreadable += 1,
        }
    }
    counts.print(files.len());
    Ok(())
}

/// The session files in `folder` and in the folders right below it.
fn session_files(folder: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut add = |path: PathBuf| {
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            files.push(path);
        }
    };
    for entry in folder.read_dir()? {
        let path = entry?.path();
        match path.read_dir() {
            Ok(below) => below.flatten().for_each(|entry| add(entry.path())),
            Err(_) => add(path),
        }
    }
    files.sort();
    Ok(files)
}

impl Counts {
    fn replay(&mut self, job: &SavedJob, indexes: &mut [Index]) {
        let Some(task) = &job.task else {
            self.without_task += 1;
            return;
        };
        let commit = job.start_commit.as_deref().unwrap_or_default();
        for index in indexes {
            match index.commit(commit) {
                Ok(None) => continue,
                Ok(Some(files)) => {
                    self.compared += 1;
                    let there = job.changed.iter().filter(|path| files.contains(path));
                    let there: BTreeSet<&String> = there.collect();
                    self.only_new_files += usize::from(there.is_empty());
                    let start = Instant::now();
                    match index.pack(&files, task) {
                        Ok(Some(pack)) => {
                            self.milliseconds.push(start.elapsed().as_millis() as usize);
                            self.judge(&pack, &there);
                        }
                        Ok(None) => {}
                        Err(_) => self.failed += 1,
                    }
                }
                Err(_) => self.failed += 1,
            }
            return;
        }
        self.without_commit += 1;
    }

    fn judge(&mut self, pack: &Pack, changed: &BTreeSet<&String>) {
        self.packs += 1;
        self.tokens.push(pack.tokens());
        let mut hit = false;
        for (shown, count) in [
            (&pack.definitions, &mut self.definitions),
            (&pack.outlines, &mut self.outlines),
            (&pack.tests, &mut self.tests),
            (&pack.related, &mut self.related),
        ] {
            let holds = shown.iter().any(|path| changed.contains(path));
            *count += usize::from(holds);
            hit |= holds;
        }
        self.hits += usize::from(hit);
    }

    fn print(mut self, files: usize) {
        println!("session files: {files}, unreadable: {}", self.unreadable);
        println!("factory jobs that changed a file: {}", self.jobs);
        println!("  first message not stored: {}", self.without_task);
        println!("  start commit in no repository: {}", self.without_commit);
        println!("  failed: {}", self.failed);
        println!("jobs compared: {}", self.compared);
        println!(
            "  changed only files that were new: {}",
            self.only_new_files
        );
        println!("packs: {}", self.packs);
        let percent = self.hits * 100 / self.packs.max(1);
        println!(
            "  with a file that the job changed: {} ({percent}%)",
            self.hits
        );
        println!("    among the definitions: {}", self.definitions);
        println!("    among the outlines: {}", self.outlines);
        println!("    among the tests: {}", self.tests);
        println!("    among the related files: {}", self.related);
        print_spread("tokens of a pack, about", &mut self.tokens);
        print_spread("milliseconds for a pack", &mut self.milliseconds);
        let verdict = match self.packs > 0 && percent >= ENOUGH_PERCENT {
            true => "yes",
            false => "no",
        };
        println!("at least {ENOUGH_PERCENT}%: {verdict}");
    }
}

fn print_spread(what: &str, values: &mut [usize]) {
    values.sort_unstable();
    if let Some(most) = values.last() {
        let median = values[values.len() / 2];
        println!("{what}: median {median}, most {most}");
    }
}
