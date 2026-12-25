//! Would a starting pack have shown saved factory jobs the code they changed?
//!
//!   ocean-code-replay --sessions <folder> --repo <folder> --index <folder>
//!
//! Builds the pack of each job at the commit where the job started, and prints
//! counts. Neither its output nor its errors may hold a name, a path or a word of
//! a task, because the counts are published. It writes to the index folder only.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use clap::Parser;
use ocean_agent::SavedJob;
use ocean_code::{Index, Pack, Task, PACK_TIME_LIMIT};

/// Below this share of packs with a file that the job changed, packs are not worth
/// their tokens. A job that only made new files does not count: no pack can hold them.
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
    packs: usize,
    only_new_files: usize,
    hits: usize,
    definitions: usize,
    outlines: usize,
    tests: usize,
    related: usize,
    cut_short: usize,
    tokens: Vec<usize>,
    times: Vec<Duration>,
    /// Of each part, in the order of [`PARTS`].
    parts: [Vec<Duration>; 4],
}

const PARTS: [&str; 4] = [
    "to find what the task names",
    "to read its code",
    "to find its tests",
    "to find what changes with it",
];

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
                    let start = Instant::now();
                    let task = Task {
                        text: task,
                        tagged: true,
                        until: start + PACK_TIME_LIMIT,
                    };
                    match index.pack(&files, &task) {
                        Ok(Some(pack)) => {
                            self.times.push(start.elapsed());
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
        self.only_new_files += usize::from(changed.is_empty());
        self.cut_short += usize::from(pack.is_cut_short);
        self.tokens.push(pack.tokens());
        let times = pack.times;
        let times = [times.names, times.code, times.tests, times.related];
        for (part, time) in self.parts.iter_mut().zip(times) {
            part.push(time);
        }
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
        println!("packs: {}", self.packs);
        println!(
            "  for a job that only made new files: {}",
            self.only_new_files
        );
        let others = self.packs - self.only_new_files;
        let percent = self.hits * 100 / others.max(1);
        println!("  for the other jobs: {others}");
        println!(
            "  with a file that the job changed: {} ({percent}%)",
            self.hits
        );
        println!("    among the definitions: {}", self.definitions);
        println!("    among the outlines: {}", self.outlines);
        println!("    among the tests: {}", self.tests);
        println!("    among the related files: {}", self.related);
        println!("  cut short for lack of time: {}", self.cut_short);
        print_spread("tokens of a pack, about", &mut self.tokens);
        let print_times = |what: &str, times: &[Duration]| {
            let mut times: Vec<_> = times.iter().map(|t| t.as_millis() as usize).collect();
            print_spread(what, &mut times);
        };
        print_times("milliseconds for a pack", &self.times);
        for (part, times) in PARTS.iter().zip(&self.parts) {
            print_times(&format!("  {part}"), times);
        }
        let verdict = match others > 0 && percent >= ENOUGH_PERCENT {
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
