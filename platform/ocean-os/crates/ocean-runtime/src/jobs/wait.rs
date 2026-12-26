//! What a chat can wait for, and how to see whether it has happened.
//!
//! [`Watch::look`] looks once at a disk, and [`Page::look`] at an address. How often, for
//! how long, and who hears of it is the business of the [`JobHost`](super::JobHost), which
//! also knows the checks of a commit.

use std::fs::{self, File, Metadata};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use regex::bytes::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{text, Folder, Stream};
use crate::tools::path::resolve_against_cwd;

mod page;

pub use page::Page;

/// How long a wait lasts that names no limit, and the longest one.
pub const DEFAULT_LIMIT: Duration = Duration::from_secs(60 * 60);
pub const LONGEST: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// The most that one call holds its turn, in a chat that does not go on by itself.
pub const HOLDS: Duration = Duration::from_secs(10 * 60);

/// How much of a file from before the call counts.
const BEFORE_BYTES: u64 = 1024 * 1024;
const CHUNK_BYTES: usize = 1024 * 1024;
/// The most that one look reads. The next one goes on there.
const LOOK_CHUNKS: usize = 64;
/// A look begins no other chunk after so long. What a slow disk has read by then counts.
const LOOK_TIME: Duration = Duration::from_secs(5);
/// How much of a longer line is searched together.
const LINE_BYTES: usize = 64 * 1024;
/// How much of what has been searched a look reads again, to see that it is still there.
const KNOWN_BYTES: u64 = 64 * 1024;
const SHOWN_LINE_BYTES: usize = 1_000;
/// A program that starts anew replaces its log. So a file is gone when it was missing in
/// this many looks in a row.
const GONE_AFTER: u32 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum What {
    /// A job of the chat ends.
    Job,
    /// A file, or what a job prints, has a line that matches.
    Line,
    /// A file is there or, if its version is known, is another one.
    File,
    /// An address answers and, with a pattern, its page has a line that matches.
    Url,
    /// All checks of a commit on GitHub are done.
    Checks,
    /// The limit is over.
    Time,
}

impl What {
    pub const ALL: [Self; 6] = [
        Self::Job,
        Self::Line,
        Self::File,
        Self::Url,
        Self::Checks,
        Self::Time,
    ];

    /// What a model writes, and when it is over.
    pub(crate) fn words(self) -> (&'static str, &'static str) {
        match self {
            Self::Job => ("job", "it ends"),
            Self::Line => ("line", "a file or job output has a line that matches"),
            Self::File => ("file", "it exists"),
            Self::Url => (
                "url",
                "it answers 2xx, with a matching line if you give a pattern",
            ),
            Self::Checks => ("checks", "all checks of a GitHub commit are done"),
            Self::Time => ("time", "limit_secs are over"),
        }
    }
}

/// What somebody waits for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wait {
    pub what: What,
    /// The number of a job, an absolute path, an address or a commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    pub limit_secs: u64,
}

impl Wait {
    pub fn time(limit: Duration) -> Self {
        Self {
            what: What::Time,
            target: None,
            pattern: None,
            limit_secs: limit.as_secs() + u64::from(limit.subsec_nanos() > 0),
        }
    }

    /// Read the arguments of a call that was made in `cwd`.
    pub fn parse(args: &Value, cwd: &Path) -> Result<Self, String> {
        let what = What::deserialize(&args["what"])
            .map_err(|_| "'what' must be 'job', 'line', 'file', 'url', 'checks' or 'time'")?;
        let text = |name: &str| match &args[name] {
            Value::String(text) => Some(text.trim().to_owned()).filter(|text| !text.is_empty()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        };
        let longest = LONGEST.as_secs();
        let limit_secs = match &args["limit_secs"] {
            Value::Null if what == What::Time => {
                return Err("'time' needs 'limit_secs': how long to wait".into());
            }
            Value::Null => DEFAULT_LIMIT.as_secs(),
            limit => limit
                .as_u64()
                .filter(|limit| (1..=longest).contains(limit))
                .ok_or_else(|| format!("'limit_secs' must be 1 to {longest}"))?,
        };
        let target = text("target").map(|target| {
            let number = target.strip_prefix("job ").unwrap_or(&target);
            match (what, number.parse::<u32>()) {
                (What::Job | What::Line, Ok(number)) => number.to_string(),
                (What::Url | What::Checks, _) => target,
                _ => {
                    let path = resolve_against_cwd(Some(cwd), &target);
                    path.to_string_lossy().into_owned()
                }
            }
        });
        let wait = Self {
            what,
            target: target.filter(|_| what != What::Time),
            pattern: text("pattern").filter(|pattern| match what {
                What::Line | What::Url => true,
                // Some models fill in every argument.
                What::File => is_version(pattern),
                What::Job | What::Checks | What::Time => false,
            }),
            limit_secs,
        };
        match what {
            What::Job if wait.job().is_none() => Err("'target' must be the number of a job".into()),
            What::Line if wait.target.is_none() || wait.pattern.is_none() => {
                Err("'line' needs 'target' and 'pattern'".into())
            }
            What::File if wait.target.is_none() => Err("'file' needs 'target'".into()),
            What::Url if !wait.target.as_deref().is_some_and(page::is_address) => {
                Err("'url' needs an http or https address without a login as 'target'".into())
            }
            _ => Ok(wait),
        }
    }

    pub fn limit(&self) -> Duration {
        Duration::from_secs(self.limit_secs)
    }

    /// The job that it is about.
    pub fn job(&self) -> Option<i64> {
        let target = self.target.as_ref()?;
        let can_be_job = matches!(self.what, What::Job | What::Line);
        target.parse().ok().filter(|_| can_be_job)
    }

    /// The file that it is about.
    pub fn path(&self) -> Option<&Path> {
        let is_file = matches!(self.what, What::Line | What::File) && self.job().is_none();
        let target = self.target.as_deref().filter(|_| is_file);
        target.map(Path::new)
    }

    /// The same in words, where a list of jobs has the command.
    pub fn words(&self) -> String {
        let target = self.target.as_deref().unwrap_or_default();
        let target = match self.job() {
            Some(number) => format!("job {number}"),
            None => target.to_owned(),
        };
        match (self.what, &self.pattern) {
            (What::Line, Some(pattern)) => format!("wait_for line \"{pattern}\" in {target}"),
            (What::File, Some(_)) => format!("wait_for change of {target}"),
            (What::Url, Some(pattern)) => format!("wait_for \"{pattern}\" at {target}"),
            (What::Checks, _) => format!("wait_for checks of {target}"),
            (What::Time, _) => format!("wait_for {}", text::duration(self.limit())),
            _ => format!("wait_for {target}"),
        }
    }
}

/// What a look has found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// Whether it can happen no more, because what it was about is gone.
    pub is_gone: bool,
    /// In a few words of Ocean's own.
    pub how: String,
    /// More about it, or the line that was found.
    pub more: String,
}

impl Seen {
    pub fn happened(how: impl Into<String>, more: String) -> Self {
        Self {
            is_gone: false,
            how: how.into(),
            more,
        }
    }

    pub fn gone(how: &str) -> Self {
        Self {
            is_gone: true,
            how: how.into(),
            more: String::new(),
        }
    }
}

/// How far a file has been searched.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Searched {
    /// `None` before the first look.
    to: Option<u64>,
    /// A hash of the last [`KNOWN_BYTES`] before that, or `None` when the file has not been
    /// there. A program can write a file anew in its place and make it as long as before,
    /// so only this says whether the rest is new.
    known: Option<String>,
    /// Whether the last look ended before the text did.
    #[serde(skip)]
    is_behind: bool,
}

/// Looks for what a [`Wait`] is about. Nothing here can wait, but the disk.
#[derive(Clone)]
pub struct Watch {
    wait: Wait,
    pattern: Option<Regex>,
    /// Of the file, or of both streams of the job.
    searched: Vec<Searched>,
    folder: Option<Folder>,
    missing: u32,
}

impl Watch {
    /// `folder` has what the job printed, if the wait is about one. `searched` comes from
    /// an earlier watch for the same.
    pub fn new(
        wait: Wait,
        folder: Option<Folder>,
        searched: Vec<Searched>,
    ) -> Result<Self, String> {
        let pattern = wait.pattern.as_deref().filter(|_| wait.what == What::Line);
        Ok(Self {
            pattern: pattern.map(regex).transpose()?,
            wait,
            searched,
            folder,
            missing: 0,
        })
    }

    /// The file that a person or a model named, if it is about one. Its disk may not answer.
    pub fn path(&self) -> Option<&Path> {
        self.wait.path()
    }

    pub fn searched(&self) -> &[Searched] {
        &self.searched
    }

    /// Whether the last look has left something that is already there to the next one.
    pub fn is_behind(&self) -> bool {
        self.searched.iter().any(|text| text.is_behind)
    }

    /// Whether it has happened. An error says why nobody can tell now.
    pub fn look(&mut self) -> Result<Option<Seen>, String> {
        let is_known = self.wait.pattern.is_some();
        let seen = match (self.wait.what, self.wait.path().map(Path::to_owned)) {
            (What::Line, path) => self.look_for_line(path),
            (What::File, Some(path)) => fs::metadata(&path).map(|file| self.look_at(&file)),
            _ => Ok(None),
        };
        match seen {
            Ok(seen) => {
                self.missing = 0;
                Ok(seen)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.missing += 1;
                let was_there = match self.wait.what {
                    What::Line => self.searched.iter().any(|file| file.known.is_some()),
                    _ => is_known,
                };
                let is_gone = was_there && self.missing >= GONE_AFTER;
                Ok(is_gone.then(|| Seen::gone("the file is gone")))
            }
            Err(error) => {
                let target = self.wait.target.as_deref().unwrap_or_default();
                Err(format!("{target}: {error}"))
            }
        }
    }

    fn look_at(&self, file: &Metadata) -> Option<Seen> {
        let version = version(file);
        let how = match &self.wait.pattern {
            Some(known) if *known == version => return None,
            Some(_) => "the file has changed",
            None => "the file is there",
        };
        let changed = file.modified().ok().and_then(|at| at.elapsed().ok());
        let ago = changed.map_or("now".into(), |ago| format!("{} ago", text::duration(ago)));
        let more = format!(
            "It has {} bytes and was changed {ago}. To wait for the next change, use the pattern \
             {version}.",
            file.len()
        );
        Some(Seen::happened(how, more))
    }

    fn look_for_line(&mut self, path: Option<PathBuf>) -> io::Result<Option<Seen>> {
        let Some(pattern) = &self.pattern else {
            return Ok(None);
        };
        let line = match (path, &self.folder) {
            (Some(path), _) => {
                self.searched.resize_with(1, Searched::default);
                let searched = &mut self.searched[0];
                match Text::open(&path) {
                    Ok(mut text) => searched.find(&mut text, pattern)?,
                    Err(error) => {
                        // What is there later is new.
                        if error.kind() == io::ErrorKind::NotFound {
                            searched.to.get_or_insert(0);
                        }
                        return Err(error);
                    }
                }
            }
            (None, Some(folder)) => {
                self.searched.resize_with(2, Searched::default);
                let mut found = None;
                for (stream, searched) in Stream::ALL.into_iter().zip(&mut self.searched) {
                    let mut text = Text::Printed(folder, stream);
                    found = found.or(searched.find(&mut text, pattern)?);
                }
                found
            }
            (None, None) => None,
        };
        Ok(line.map(|line| Seen::happened("the line is there", line)))
    }
}

/// Whoever knows this about a file can tell whether it has changed since.
fn version(file: &Metadata) -> String {
    let changed = file.modified().ok();
    let changed = changed.and_then(|at| at.duration_since(UNIX_EPOCH).ok());
    let changed = changed.unwrap_or_default().as_nanos();
    format!("{changed}-{}-{}", file.len(), inode(file))
}

fn is_version(text: &str) -> bool {
    let parts: Vec<_> = text.split('-').collect();
    let is_number = |part: &&str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    parts.len() == 3 && parts.iter().all(is_number)
}

#[cfg(unix)]
fn inode(file: &Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::ino(file)
}

#[cfg(not(unix))]
fn inode(_: &Metadata) -> u64 {
    0
}

/// Something with lines, to which more is added at its end.
enum Text<'a> {
    /// With its length when it was opened.
    File(File, u64),
    Printed(&'a Folder, Stream),
}

impl Text<'_> {
    fn open(path: &Path) -> io::Result<Self> {
        // Before it is opened: that would wait for the other end of a pipe.
        if !fs::metadata(path)?.is_file() {
            return Err(io::Error::other("this is no file"));
        }
        let file = File::open(path)?;
        let length = file.metadata()?.len();
        Ok(Self::File(file, length))
    }

    fn length(&self) -> u64 {
        match self {
            Self::File(_, length) => *length,
            Self::Printed(folder, stream) => folder.printed(*stream),
        }
    }

    /// Whether nothing came after these `bytes` when they were read. What a job printed can
    /// have a gap there.
    fn ends_with(&self, from: u64, bytes: &[u8]) -> bool {
        match self {
            Self::File(..) => bytes.len() < CHUNK_BYTES,
            Self::Printed(..) => from + bytes.len() as u64 >= self.length(),
        }
    }

    /// How much before `at` a look reads again. What a job has printed never changes.
    fn known_before(&self, at: u64) -> usize {
        match self {
            Self::File(..) => at.min(KNOWN_BYTES) as usize,
            Self::Printed(..) => 0,
        }
    }

    /// Up to [`CHUNK_BYTES`] from `offset` on, or from where the text goes on after a gap.
    fn read(&mut self, offset: u64) -> io::Result<(u64, Vec<u8>)> {
        match self {
            Self::File(file, _) => {
                let mut bytes = Vec::new();
                file.seek(SeekFrom::Start(offset))?;
                file.take(CHUNK_BYTES as u64).read_to_end(&mut bytes)?;
                Ok((offset, bytes))
            }
            Self::Printed(folder, stream) => {
                let part = folder.read(*stream, offset, CHUNK_BYTES);
                Ok((part.from, part.bytes))
            }
        }
    }
}

impl Searched {
    /// The first line that matches, from where the last look ended. A line without an
    /// end counts, because a program can wait for an answer there. It is searched again
    /// by the next look, which can find more of it.
    fn find(&mut self, text: &mut Text<'_>, pattern: &Regex) -> io::Result<Option<String>> {
        let mut at = self
            .to
            .unwrap_or(text.length().saturating_sub(BEFORE_BYTES));
        let begun = Instant::now();
        for chunk in 0..LOOK_CHUNKS {
            if chunk > 0 && begun.elapsed() >= LOOK_TIME {
                break;
            }
            let before = text.known_before(at);
            // In one piece, so that nobody can write the file anew in between.
            let (from, bytes) = text.read(at - before as u64)?;
            let known = bytes.get(..before);
            let is_same = |bytes: &&[u8]| self.known.as_ref().is_none_or(|it| *it == hash(bytes));
            if known.filter(is_same).is_none() {
                *self = Self {
                    to: Some(0),
                    known: None,
                    is_behind: true,
                };
                at = 0;
                continue;
            }
            let new = &bytes[before..];
            if let Some(line) = matching_line(new, pattern) {
                return Ok(Some(line));
            }
            let is_last = text.ends_with(from, &bytes) || new.is_empty();
            let searched = if is_last || bytes.len() == CHUNK_BYTES {
                let line = new.iter().rposition(|byte| *byte == b'\n');
                let line = line.map_or(0, |end| end + 1);
                // Of a very long line only the end is searched once more.
                before + line.max(new.len().saturating_sub(LINE_BYTES))
            } else {
                // What comes next is no longer kept.
                bytes.len()
            };
            at = from + searched as u64;
            let known = &bytes[searched - text.known_before(at)..searched];
            *self = Self {
                to: Some(at),
                known: Some(hash(known)),
                is_behind: !is_last,
            };
            if is_last {
                break;
            }
        }
        Ok(None)
    }
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn regex(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|error| format!("'pattern': {error}"))
}

/// The first line that matches, or as much of it as anybody wants to read.
fn matching_line(bytes: &[u8], pattern: &Regex) -> Option<String> {
    let mut lines = bytes
        .split(|byte| *byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .filter(|line| !line.is_empty());
    let line = lines.find(|line| pattern.is_match(line))?;
    let line = String::from_utf8_lossy(line);
    Some(text::start(&line, SHOWN_LINE_BYTES).to_owned())
}

#[cfg(test)]
mod tests;
