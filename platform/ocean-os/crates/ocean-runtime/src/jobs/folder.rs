//! The folder of one job. Only its owner can read it.
//!
//! - `alive` is locked for as long as the runner lives.
//! - `stop` is a named pipe. A byte in it stops the job.
//! - `out` and `err` hold the first 64 MiB of each stream. `out-<from>` is a later
//!   piece of 1 MiB that begins at that byte; the last two are kept.
//! - `shell` tells how the shell ended when something that it started goes on.
//! - `group` is the process group in which the command started, and `guard` says where
//!   the delete guard writes down what it refuses to the command.
//! - `exit` tells how the job ended. A runner that is gone without it was killed.

// Without Unix sessions no folder can be created, so nobody uses the rest.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::Duration;

use serde::{de::DeserializeOwned, Deserialize, Serialize};

const FIRST_BYTES: u64 = 64 * 1024 * 1024;
const PIECE_BYTES: u64 = 1024 * 1024;
const PIECES_KEPT: usize = 2;

const ALIVE: &str = "alive";
const STOP: &str = "stop";
const SHELL: &str = "shell";
const EXIT: &str = "exit";
const GROUP: &str = "group";
const GUARD: &str = "guard";
/// Where the shell of a pipeline leaves the exit codes of its stages.
pub(crate) const STAGES: &str = "stages";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Out,
    Err,
}

impl Stream {
    pub const ALL: [Self; 2] = [Self::Out, Self::Err];

    pub fn name(self) -> &'static str {
        match self {
            Self::Out => "out",
            Self::Err => "err",
        }
    }
}

/// How a shell ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellExit {
    pub code: i32,
    /// What else there is to say, such as a failed stage of a pipeline.
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum How {
    /// Nothing of the command is left.
    Ended,
    /// Somebody stopped it.
    Stopped,
    TimedOut,
    NotStarted(String),
}

/// How a job ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct End {
    pub how: How,
    /// `None` when the shell had not ended by itself.
    pub shell: Option<ShellExit>,
    /// How many bytes each stream gave.
    pub printed: [u64; 2],
    pub ended_ms: i64,
}

/// A part of a stream.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Part {
    /// Where it begins. That is later than asked when what was there is gone.
    pub from: u64,
    pub bytes: Vec<u8>,
}

/// The program that runs a job: this one, in the role of [`super::runner`].
#[derive(Debug, Clone)]
pub struct Runner {
    pub program: PathBuf,
    /// What comes before the role.
    pub arguments: Vec<OsString>,
}

impl Runner {
    pub fn this_program() -> io::Result<Self> {
        // An update may have replaced or removed the file this process came from.
        let program = if cfg!(target_os = "linux") {
            "/proc/self/exe".into()
        } else {
            std::env::current_exe()?
        };
        Ok(Self {
            program,
            arguments: Vec::new(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder(PathBuf);

impl Folder {
    pub fn at(path: PathBuf) -> Self {
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Fails if the folder is there already, and where there are no Unix sessions.
    #[cfg(unix)]
    pub fn create(&self) -> io::Result<()> {
        use std::os::unix::{ffi::OsStrExt, fs::DirBuilderExt};
        let mut folders = fs::DirBuilder::new();
        folders.mode(0o700);
        if let Some(parent) = self.0.parent() {
            folders.recursive(true).create(parent)?;
        }
        folders.recursive(false).create(&self.0)?;
        private_file(&self.0.join(ALIVE))?;
        let pipe = self.0.join(STOP);
        let pipe = std::ffi::CString::new(pipe.as_os_str().as_bytes())?;
        // SAFETY: the call reads one string that ends with a zero byte.
        match unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) } {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }

    #[cfg(not(unix))]
    pub fn create(&self) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Start a runner for `command`, with its environment and in its folder. The
    /// command is killed when it takes longer than `limit`.
    #[cfg(unix)]
    pub fn start(&self, runner: &Runner, command: &Command, limit: Duration) -> io::Result<Child> {
        // Both belong to the runner from its first moment. A lock goes with the
        // open file, and what is in a pipe stays there while somebody has it open.
        let alive = File::open(self.0.join(ALIVE))?;
        lock(&alive, libc::LOCK_EX | libc::LOCK_NB)?;
        let stop = self.pipe()?;
        let mut program = ocean_spawn::command(&runner.program, ocean_spawn::Purpose::Watcher);
        program
            .args(&runner.arguments)
            .arg(super::runner::ROLE)
            .arg(&self.0)
            .arg(limit.as_millis().to_string())
            .arg(command.get_program())
            .args(command.get_args());
        for (name, value) in command.get_envs() {
            match value {
                Some(value) => program.env(name, value),
                None => program.env_remove(name),
            };
        }
        if let Some(folder) = command.get_current_dir() {
            program.current_dir(folder);
        }
        program.stdin(alive);
        program.stdout(std::process::Stdio::null());
        program.stderr(stop);
        ocean_spawn::start_apart(&mut program)
    }

    #[cfg(not(unix))]
    pub fn start(&self, _: &Runner, _: &Command, _: Duration) -> io::Result<Child> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Open for both, or opening waits for the other side.
    #[cfg(unix)]
    fn pipe(&self) -> io::Result<File> {
        let mut both = File::options();
        both.read(true).write(true).open(self.0.join(STOP))
    }

    /// Ask the runner to kill the command. It does that at once, and once it has
    /// ended this does nothing.
    pub fn stop(&self) -> io::Result<()> {
        #[cfg(unix)]
        self.pipe()?.write_all(b"x")?;
        Ok(())
    }

    /// Block until the runner has ended, however that came.
    pub fn wait(&self) -> io::Result<()> {
        #[cfg(unix)]
        lock(&File::open(self.0.join(ALIVE))?, libc::LOCK_SH)?;
        Ok(())
    }

    /// Whether the runner still lives.
    pub fn is_running(&self) -> bool {
        #[cfg(unix)]
        if let Ok(alive) = File::open(self.0.join(ALIVE)) {
            let free = lock(&alive, libc::LOCK_SH | libc::LOCK_NB);
            return free.is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock);
        }
        false
    }

    pub fn exit(&self) -> Option<End> {
        self.said(EXIT)
    }

    /// Set once the shell has ended and something that it started goes on.
    pub fn shell(&self) -> Option<ShellExit> {
        self.said(SHELL)
    }

    pub(crate) fn group(&self) -> Option<u32> {
        self.said(GROUP)
    }

    pub(crate) fn guard<T: DeserializeOwned>(&self) -> Option<T> {
        self.said(GUARD)
    }

    fn said<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        serde_json::from_slice(&fs::read(self.0.join(name)).ok()?).ok()
    }

    /// Whoever sees the file sees all of it.
    #[cfg(unix)]
    fn say(&self, name: &str, what: &impl Serialize) -> io::Result<()> {
        let unfinished = self.0.join("unfinished");
        private_file(&unfinished)?.write_all(&serde_json::to_vec(what)?)?;
        fs::rename(unfinished, self.0.join(name))
    }

    #[cfg(unix)]
    pub(super) fn say_group(&self, group: u32) -> io::Result<()> {
        self.say(GROUP, &group)
    }

    #[cfg(unix)]
    pub(crate) fn say_guard(&self, guard: &impl Serialize) -> io::Result<()> {
        self.say(GUARD, guard)
    }

    #[cfg(unix)]
    pub(super) fn say_shell(&self, exit: &ShellExit) -> io::Result<()> {
        self.say(SHELL, exit)
    }

    #[cfg(unix)]
    pub(super) fn say_exit(&self, end: &End) -> io::Result<()> {
        self.say(EXIT, end)
    }

    /// Where each kept piece of a stream begins and ends, in order.
    fn pieces(&self, stream: Stream) -> Vec<(u64, u64, PathBuf)> {
        let entries = fs::read_dir(&self.0).into_iter().flatten().flatten();
        let mut pieces: Vec<_> = entries
            .filter_map(|entry| {
                let name = entry.file_name();
                let from = match name.to_str()?.strip_prefix(stream.name())? {
                    "" => 0,
                    later => later.strip_prefix('-')?.parse().ok()?,
                };
                Some((from, from + entry.metadata().ok()?.len(), entry.path()))
            })
            .collect();
        pieces.sort_unstable();
        pieces
    }

    /// How many bytes a stream gave so far, and more than that if some could not be
    /// written.
    pub fn printed(&self, stream: Stream) -> u64 {
        match self.exit() {
            Some(end) => end.printed[stream as usize],
            None => self.pieces(stream).last().map_or(0, |(_, end, _)| *end),
        }
    }

    /// At most `limit` bytes of what is kept from `offset` on, without a gap.
    pub fn read(&self, stream: Stream, offset: u64, limit: usize) -> Part {
        let mut part = Part {
            from: offset,
            bytes: Vec::new(),
        };
        for (from, end, path) in self.pieces(stream) {
            let next = part.from + part.bytes.len() as u64;
            if end <= next || part.bytes.len() == limit {
                continue;
            }
            if from > next {
                if !part.bytes.is_empty() {
                    break;
                }
                part.from = from;
            }
            let read = || -> io::Result<Vec<u8>> {
                let mut file = File::open(path)?;
                file.seek(SeekFrom::Start(next.max(from) - from))?;
                let mut bytes = Vec::new();
                let room = limit - part.bytes.len();
                file.take(room as u64).read_to_end(&mut bytes)?;
                Ok(bytes)
            };
            // A piece can go while this looks at it. The next one may be there.
            part.bytes.extend(read().unwrap_or_default());
        }
        part
    }
}

#[cfg(unix)]
fn private_file(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = File::options();
    file.write(true).create(true).truncate(true).mode(0o600);
    file.open(path)
}

#[cfg(unix)]
fn lock(file: &File, how: libc::c_int) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    loop {
        // SAFETY: the call takes two numbers, and the file is open.
        if unsafe { libc::flock(file.as_raw_fd(), how) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Writes one stream into the folder. It never fails: a command must not stop
/// because the disk is full, so what cannot be written is only counted.
#[cfg(unix)]
pub(super) struct Writer {
    folder: PathBuf,
    stream: Stream,
    piece: Option<Piece>,
    later: std::collections::VecDeque<PathBuf>,
    pub(super) printed: u64,
    first: u64,
}

#[cfg(unix)]
struct Piece {
    file: File,
    room: u64,
}

#[cfg(unix)]
impl Writer {
    pub(super) fn new(folder: &Folder, stream: Stream) -> Self {
        Self {
            folder: folder.0.clone(),
            stream,
            piece: None,
            later: Default::default(),
            printed: 0,
            first: FIRST_BYTES,
        }
    }

    pub(super) fn write(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let full = self.piece.as_ref().is_none_or(|piece| piece.room == 0);
            if full && self.next_piece().is_err() {
                self.printed += bytes.len() as u64;
                return;
            }
            let Some(piece) = &mut self.piece else { return };
            let take =
                usize::try_from(piece.room).map_or(bytes.len(), |room| room.min(bytes.len()));
            let (now, rest) = bytes.split_at(take);
            piece.room -= take as u64;
            self.printed += take as u64;
            bytes = rest;
            if piece.file.write_all(now).is_err() {
                self.piece = None;
            }
        }
    }

    fn next_piece(&mut self) -> io::Result<()> {
        self.piece = None;
        let name = self.stream.name();
        let (name, room) = match self.printed {
            0 => (name.to_owned(), self.first),
            from => (format!("{name}-{from}"), PIECE_BYTES),
        };
        let path = self.folder.join(name);
        let file = private_file(&path)?;
        if self.printed > 0 {
            self.later.push_back(path);
        }
        if self.later.len() > PIECES_KEPT {
            let _ = self.later.pop_front().map(fs::remove_file);
        }
        self.piece = Some(Piece { file, room });
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_long_stream_keeps_its_first_part_and_its_end() {
        let temp = tempfile::tempdir().unwrap();
        let folder = Folder::at(temp.path().join("jobs/1"));
        folder.create().unwrap();
        assert!(folder.create().is_err(), "a folder belongs to one job");
        let mut writer = Writer::new(&folder, Stream::Out);
        writer.first = 10;
        let piece = PIECE_BYTES as usize;
        writer.write(b"0123456");
        writer.write(b"789first");
        writer.write(&vec![b'a'; piece]);
        writer.write(&vec![b'b'; piece]);
        writer.write(b"the end");

        let total = 15 + 2 * PIECE_BYTES + 7;
        assert_eq!(
            (writer.printed, folder.printed(Stream::Out)),
            (total, total)
        );
        assert_eq!(folder.printed(Stream::Err), 0);
        let read = |from, limit| {
            let part = folder.read(Stream::Out, from, limit);
            (part.from, String::from_utf8(part.bytes).unwrap())
        };
        assert_eq!(read(0, 100), (0, "0123456789".into()));
        assert_eq!(read(4, 3), (4, "456".into()));
        // What followed is gone, so the next part begins later.
        assert_eq!(read(10, 6), (10 + PIECE_BYTES, "aaaaab".into()));
        assert_eq!(read(total - 7, 100), (total - 7, "the end".into()));
        assert_eq!(read(total, 100), (total, String::new()));
        // From one piece into the next.
        let (_, end) = read(total - PIECE_BYTES, 2 * piece);
        assert!(end.len() == piece && end.ends_with("bbthe end"));
    }
}
