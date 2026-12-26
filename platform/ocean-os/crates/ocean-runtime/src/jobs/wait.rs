//! What a chat can wait for, and how to see whether it has happened.
//!
//! [`Watch::look`] looks once. How often it looks, for how long, and who hears of it is
//! the business of the [`JobHost`](super::JobHost).

use std::fs::{self, File, Metadata};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use regex::bytes::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{text, Folder, Stream};
use crate::tools::path::resolve_against_cwd;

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
/// How much of a longer line is searched together.
const LINE_BYTES: usize = 64 * 1024;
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
    /// The limit is over.
    Time,
}

/// What somebody waits for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wait {
    pub what: What,
    /// The number of a job or an absolute path.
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
            .map_err(|_| "'what' must be 'job', 'line', 'file' or 'time'")?;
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
                What::Line => true,
                // Some models fill in every argument.
                What::File => is_version(pattern),
                What::Job | What::Time => false,
            }),
            limit_secs,
        };
        match what {
            What::Job if wait.job().is_none() => Err("'target' must be the number of a job".into()),
            What::Line if wait.target.is_none() || wait.pattern.is_none() => {
                Err("'line' needs 'target' and 'pattern'".into())
            }
            What::File if wait.target.is_none() => Err("'file' needs 'target'".into()),
            _ => Ok(wait),
        }
    }

    pub fn limit(&self) -> Duration {
        Duration::from_secs(self.limit_secs)
    }

    /// The job that it is about.
    pub fn job(&self) -> Option<i64> {
        self.target.as_ref()?.parse().ok()
    }

    /// The file that it is about.
    pub fn path(&self) -> Option<&Path> {
        match self.job() {
            None => self.target.as_deref().map(Path::new),
            Some(_) => None,
        }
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
    fn happened(how: &str, more: String) -> Self {
        let how = how.into();
        Self {
            is_gone: false,
            how,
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
    /// Which file that was. Another one is searched from its start.
    inode: u64,
    /// How long it was when all of it was searched.
    #[serde(skip)]
    length: Option<u64>,
}

/// Looks for what a [`Wait`] is about. Nothing here can wait, but the disk.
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
        let pattern = pattern.map(Regex::new).transpose();
        let pattern = pattern.map_err(|error| format!("'pattern': {error}"))?;
        Ok(Self {
            wait,
            pattern,
            searched,
            folder,
            missing: 0,
        })
    }

    pub fn searched(&self) -> &[Searched] {
        &self.searched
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
                    What::Line => self.searched.iter().any(|file| file.inode != 0),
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

/// Any number will do that is not zero: the length tells whether a file began anew.
#[cfg(not(unix))]
fn inode(_: &Metadata) -> u64 {
    1
}

/// Something with lines, to which more is added at its end.
enum Text<'a> {
    File(File, Metadata),
    Printed(&'a Folder, Stream),
}

impl Text<'_> {
    fn open(path: &Path) -> io::Result<Self> {
        // Before it is opened: that would wait for the other end of a pipe.
        if !fs::metadata(path)?.is_file() {
            return Err(io::Error::other("this is no file"));
        }
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        Ok(Self::File(file, metadata))
    }

    fn length(&self) -> u64 {
        match self {
            Self::File(_, metadata) => metadata.len(),
            Self::Printed(folder, stream) => folder.printed(*stream),
        }
    }

    fn inode(&self) -> u64 {
        match self {
            Self::File(_, metadata) => inode(metadata),
            Self::Printed(..) => 1,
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
    /// when there is more of it.
    fn find(&mut self, text: &mut Text<'_>, pattern: &Regex) -> io::Result<Option<String>> {
        let (length, inode) = (text.length(), text.inode());
        let is_same = self.inode == inode || self.inode == 0;
        if is_same && self.length == Some(length) {
            return Ok(None);
        }
        let mut at = match self.to {
            None => length.saturating_sub(BEFORE_BYTES),
            Some(to) if is_same && to <= length => to,
            Some(_) => 0,
        };
        self.inode = inode;
        self.length = None;
        for _ in 0..LOOK_CHUNKS {
            let (from, bytes) = text.read(at)?;
            let mut lines = lines(&bytes);
            if let Some(line) = lines.find(|line| pattern.is_match(line)) {
                let line = String::from_utf8_lossy(line);
                return Ok(Some(text::start(&line, SHOWN_LINE_BYTES).to_owned()));
            }
            let end = from + bytes.len() as u64;
            let is_last = end >= length || bytes.is_empty();
            at = if is_last || bytes.len() == CHUNK_BYTES {
                let line = bytes.iter().rposition(|byte| *byte == b'\n');
                let line = line.map_or(0, |end| end + 1);
                // Of a very long line only the end is searched once more.
                from + line.max(bytes.len().saturating_sub(LINE_BYTES)) as u64
            } else {
                // What comes next is no longer kept.
                end
            };
            self.to = Some(at);
            if is_last {
                self.length = (end >= length).then_some(length);
                break;
            }
        }
        Ok(None)
    }
}

fn lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    let lines = bytes.split(|byte| *byte == b'\n');
    lines
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .filter(|line| !line.is_empty())
}

#[cfg(test)]
mod tests;
