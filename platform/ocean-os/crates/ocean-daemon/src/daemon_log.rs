//! The daemon's own log file: private, and limited in size.
//!
//! Supervisors and launchers hand the daemon a file to write to. Often every
//! account can read that file, and nothing ever shortens it. So the daemon
//! takes its output over. The newest part of that file moves to
//! `<state_dir>/logs/daemon.log`, the file itself is emptied, and whatever this
//! process and its children print from then on goes to the new place.

use std::{
    fs::{self, DirBuilder, File, OpenOptions, Permissions},
    io::{self, IsTerminal, Read, Seek, SeekFrom, Write},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::PathBuf,
    sync::{Mutex, MutexGuard, OnceLock, PoisonError},
    thread,
    time::Duration,
};

/// The most that one log file holds.
const MAX_BYTES: u64 = 20 * 1024 * 1024;
/// How many full files stay beside the current one, as `daemon.log.1` (the
/// newest) to `daemon.log.5`.
const KEPT: usize = 5;
/// How often the size is checked while the daemon itself logs nothing. Its
/// child processes write to the same file.
const SIZE_CHECK: Duration = Duration::from_secs(60);

static LOG: OnceLock<Mutex<Log>> = OnceLock::new();

/// The writer for log lines: the daemon's own file once there is one, and its
/// output until then.
pub(crate) fn output() -> impl Write {
    Output(LOG.get())
}

struct Output<'a>(Option<&'a Mutex<Log>>);

impl Write for Output<'_> {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        match self.0 {
            // On a full disk the line is lost. An error would be printed to the
            // same file, and a failed print panics.
            Some(log) => drop(lock(log).append(line)),
            None => io::stdout().write_all(line)?,
        }
        Ok(line.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stdout().flush()
    }
}

fn lock(log: &Mutex<Log>) -> MutexGuard<'_, Log> {
    log.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether log lines get colour codes. Outside a terminal those hide the names
/// and values that people search for.
pub(crate) fn in_colour() -> bool {
    io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
}

/// Moves this process's output into the daemon's own log if it goes to a file.
///
/// Call this once no second daemon can run on the same config folder, and before
/// any child process inherits the output. A terminal, a pipe and the system
/// journal stay as they are. Under `OCEAN_UNSUPERVISED` a file becomes private
/// but stays in use: whoever starts a daemon that way reads the file they gave
/// it.
pub(crate) fn take_over_output() {
    let (stdout, stderr) = (io::stdout(), io::stderr());
    let (out, err) = (private_file(stdout.as_fd()), private_file(stderr.as_fd()));
    if crate::startup::unsupervised() {
        return;
    }
    let Some(out) = out else {
        return;
    };
    let taken_over = folder().and_then(|logs| {
        let mut log = Log::open(logs.join("daemon.log"), MAX_BYTES)?;
        log.take_over(stdout.as_fd(), out)?;
        if let Some(err) = err {
            log.take_over(stderr.as_fd(), err)?;
        }
        Ok(log)
    });
    match taken_over {
        Ok(log) => {
            let log = LOG.get_or_init(|| Mutex::new(log));
            thread::spawn(move || loop {
                thread::sleep(SIZE_CHECK);
                let _ = lock(log).append(b"");
            });
        }
        Err(error) => tracing::warn!(%error, "the daemon keeps the log file it was started with"),
    }
}

/// The private folder for the daemon's log and its reports.
pub(crate) fn folder() -> io::Result<PathBuf> {
    let logs = ocean_providers::default_state_dir()
        .ok_or_else(|| io::Error::other("there is no state folder"))?
        .join("logs");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&logs)?;
    fs::set_permissions(&logs, Permissions::from_mode(0o700))?;
    Ok(logs)
}

struct Log {
    path: PathBuf,
    file: File,
    max_bytes: u64,
}

impl Log {
    fn open(path: PathBuf, max_bytes: u64) -> io::Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&path)?;
        // The mode above is for a new file only.
        file.set_permissions(Permissions::from_mode(0o600))?;
        Ok(Self {
            path,
            file,
            max_bytes,
        })
    }

    fn append(&mut self, text: &[u8]) -> io::Result<()> {
        // Of a text that is larger than a whole file, the end is kept.
        let text = &text[text.len().saturating_sub(self.max_bytes as usize)..];
        if self.file.metadata()?.len() + text.len() as u64 > self.max_bytes {
            let kept = self.keep_full_file();
            self.file.set_len(0)?;
            if let Err(error) = kept {
                writeln!(
                    self.file,
                    "ocean-daemon: the log before this line is lost: {error}"
                )?;
            }
        }
        self.file.write_all(text)
    }

    /// Saves the text as `.1`, after the text there moved to `.2` and so on.
    ///
    /// The file itself cannot move there, because child processes keep writing
    /// to it for as long as they run.
    fn keep_full_file(&self) -> io::Result<()> {
        let text = newest(File::open(&self.path)?, self.max_bytes)?;
        for n in (1..KEPT).rev() {
            match fs::rename(self.full_file(n), self.full_file(n + 1)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(self.full_file(1))?
            .write_all(&text)
    }

    fn full_file(&self, n: usize) -> PathBuf {
        let mut path = self.path.clone().into_os_string();
        path.push(format!(".{n}"));
        path.into()
    }

    /// Sends `output`, which goes to the file `old` now, to this log.
    fn take_over(&mut self, output: BorrowedFd<'_>, old: File) -> io::Result<()> {
        // SAFETY: both descriptors are open.
        if unsafe { libc::dup2(self.file.as_raw_fd(), output.as_raw_fd()) } == -1 {
            return Err(io::Error::last_os_error());
        }
        if !same_file(&old, &self.file)? {
            if let Err(error) = self.take_text(old) {
                tracing::warn!(%error, "the daemon's earlier log could not be moved");
            }
        }
        Ok(())
    }

    /// Moves the newest text of `old` here and leaves one line there that says
    /// where the log is now.
    fn take_text(&mut self, mut old: File) -> io::Result<()> {
        let signpost = format!("ocean-daemon: the log is now {}\n", self.path.display());
        let path = path_of(&old)?;
        // A redirect or a link can lead to any file. Only a log may be emptied.
        if path.extension().is_some_and(|extension| extension == "log") {
            // The supervisor opened it for writing only. Do not wait, whatever
            // took its place meanwhile.
            let reader = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(path)?;
            if !same_file(&old, &reader)? {
                return Err(io::Error::other("another file took its place"));
            }
            let text = newest(reader, self.max_bytes)?;
            // The last start left the line at the top.
            self.append(text.strip_prefix(signpost.as_bytes()).unwrap_or(&text))?;
            old.set_len(0)?;
            // Not every launcher opens its file for appending.
            old.rewind()?;
        }
        old.write_all(signpost.as_bytes())
    }
}

/// The newest `max_bytes` of a file. If there is more, they start with a whole
/// line.
fn newest(mut file: File, max_bytes: u64) -> io::Result<Vec<u8>> {
    let skipped = file.metadata()?.len().saturating_sub(max_bytes);
    file.seek(SeekFrom::Start(skipped))?;
    let mut text = Vec::new();
    file.take(max_bytes).read_to_end(&mut text)?;
    if skipped > 0 {
        let rest_of_line = text.iter().position(|byte| *byte == b'\n');
        text.drain(..rest_of_line.map_or(0, |end| end + 1));
    }
    Ok(text)
}

/// The file behind `output`, from now on for its owner only. `None` for a
/// terminal, a pipe or a device.
fn private_file(output: BorrowedFd<'_>) -> Option<File> {
    let file = File::from(output.try_clone_to_owned().ok()?);
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    if let Err(error) = file.set_permissions(Permissions::from_mode(0o600)) {
        tracing::warn!(%error, "other accounts may read the file this daemon was started with");
    }
    Some(file)
}

fn same_file(a: &File, b: &File) -> io::Result<bool> {
    let (a, b) = (a.metadata()?, b.metadata()?);
    Ok((a.dev(), a.ino()) == (b.dev(), b.ino()))
}

/// Where an open file really is, without any link.
fn path_of(file: &File) -> io::Result<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStringExt;
        let mut path = vec![0u8; libc::PATH_MAX as usize];
        // SAFETY: F_GETPATH writes at most PATH_MAX bytes, the final NUL
        // included.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, path.as_mut_ptr()) } == -1 {
            return Err(io::Error::last_os_error());
        }
        path.truncate(path.iter().position(|byte| *byte == 0).unwrap_or_default());
        Ok(std::ffi::OsString::from_vec(path).into())
    }
    #[cfg(not(target_os = "macos"))]
    fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn log(folder: &Path, max_bytes: u64) -> Log {
        Log::open(folder.join("daemon.log"), max_bytes).unwrap()
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn take_over(log: &mut Log, output: &File) {
        let old = private_file(output.as_fd()).unwrap();
        log.take_over(output.as_fd(), old).unwrap();
    }

    #[test]
    fn the_log_stays_under_its_limit_and_keeps_five_full_files() {
        let folder = tempfile::tempdir().unwrap();
        let mut log = log(folder.path(), 100);
        for n in 0..200 {
            log.append(format!("line {n:03}\n").as_bytes()).unwrap();
        }
        log.append(&[b'x'; 500]).unwrap();
        log.append(b"line 200\n").unwrap();

        let mut names: Vec<_> = fs::read_dir(folder.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "daemon.log",
                "daemon.log.1",
                "daemon.log.2",
                "daemon.log.3",
                "daemon.log.4",
                "daemon.log.5"
            ]
        );
        for name in names {
            let path = folder.path().join(name);
            assert!(fs::metadata(&path).unwrap().len() <= 100, "{path:?}");
            assert_eq!(mode(&path), 0o600, "{path:?}");
        }
        let read = |path: PathBuf| fs::read_to_string(path).unwrap();
        assert_eq!(read(log.path.clone()), "line 200\n");
        assert_eq!(read(log.full_file(1)), "x".repeat(100));
        assert!(read(log.full_file(2)).ends_with("line 199\n"));
        assert!(read(log.full_file(3)).ends_with("line 197\n"));
    }

    #[test]
    fn child_processes_share_the_file_and_its_limit() {
        let folder = tempfile::tempdir().unwrap();
        let mut log = log(folder.path(), 100);
        let mut child = log.file.try_clone().unwrap();
        for n in 0..30 {
            writeln!(child, "child {n:02}").unwrap();
        }
        log.append(b"").unwrap();
        assert_eq!(fs::read_to_string(&log.path).unwrap(), "");
        let kept = fs::read_to_string(log.full_file(1)).unwrap();
        assert!(kept.starts_with("child 19\n"), "{kept}");
        assert!(kept.ends_with("child 29\n"), "{kept}");

        log.append(b"a line\n").unwrap();
        child.write_all(b"a line of the child\n").unwrap();
        assert_eq!(
            fs::read_to_string(&log.path).unwrap(),
            "a line\na line of the child\n"
        );
    }

    #[test]
    fn the_limit_holds_when_full_files_cannot_be_kept() {
        let folder = tempfile::tempdir().unwrap();
        let mut log = log(folder.path(), 100);
        // A file cannot take the name of a folder.
        fs::create_dir(log.full_file(5)).unwrap();
        fs::write(log.full_file(4), "").unwrap();
        log.append(&[b'a'; 95]).unwrap();
        log.append(b"a new line\n").unwrap();

        let text = fs::read_to_string(&log.path).unwrap();
        assert!(
            text.starts_with("ocean-daemon: the log before this line is lost: "),
            "{text}"
        );
        assert!(text.ends_with("\na new line\n"), "{text}");
    }

    #[test]
    fn a_launchers_file_moves_into_the_private_log() {
        let folder = tempfile::tempdir().unwrap();
        let mut log = log(folder.path(), 500);
        // The way launchd does it: for appending only, and readable for all.
        let path = folder.path().join("launcher.log");
        let old: String = (0..100).map(|n| format!("old line {n:03}\n")).collect();
        fs::write(&path, old).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
        let mut output = OpenOptions::new().append(true).open(&path).unwrap();
        take_over(&mut log, &output);
        output.write_all(b"a new line\n").unwrap();

        let text = fs::read_to_string(&log.path).unwrap();
        assert!(text.starts_with("old line 062\n"), "{text}");
        assert!(text.ends_with("old line 099\na new line\n"), "{text}");
        let signpost = format!("ocean-daemon: the log is now {}\n", log.path.display());
        assert_eq!(fs::read_to_string(&path).unwrap(), signpost);
        assert_eq!((mode(&path), mode(&log.path)), (0o600, 0o600));

        // The next start moves the launcher's own line, not the signpost.
        let mut output = OpenOptions::new().append(true).open(&path).unwrap();
        output.write_all(b"starting\n").unwrap();
        take_over(&mut log, &output);
        assert_eq!(fs::read_to_string(&log.path).unwrap(), "starting\n");
        assert_eq!(fs::read_to_string(&path).unwrap(), signpost);
    }

    #[test]
    fn a_file_that_is_not_opened_for_appending_gets_no_gap() {
        let folder = tempfile::tempdir().unwrap();
        let mut log = log(folder.path(), 1000);
        let path = folder.path().join("launcher.log");
        let mut output = File::create(&path).unwrap();
        output.write_all(b"starting\n").unwrap();
        take_over(&mut log, &output);
        assert_eq!(fs::read_to_string(&log.path).unwrap(), "starting\n");
        let left = fs::read_to_string(&path).unwrap();
        assert!(left.starts_with("ocean-daemon: "), "{left:?}");
    }

    #[test]
    fn a_file_that_is_no_log_keeps_its_text() {
        let folder = tempfile::tempdir().unwrap();
        let mut log = log(folder.path(), 100);
        let path = folder.path().join("notes.txt");
        fs::write(&path, "a note\n").unwrap();
        // The link has the name of a log.
        let link = folder.path().join("launcher.log");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let mut output = OpenOptions::new().append(true).open(&link).unwrap();
        take_over(&mut log, &output);
        output.write_all(b"a new line\n").unwrap();

        assert_eq!(fs::read_to_string(&log.path).unwrap(), "a new line\n");
        let left = fs::read_to_string(&path).unwrap();
        assert!(
            left.starts_with("a note\nocean-daemon: the log is now "),
            "{left}"
        );
    }

    #[test]
    fn output_that_already_goes_to_the_log_adds_to_it() {
        let folder = tempfile::tempdir().unwrap();
        let mut log = log(folder.path(), 100);
        log.append(b"an earlier line\n").unwrap();
        // Not opened for appending, so it would write over that line.
        let mut output = OpenOptions::new().write(true).open(&log.path).unwrap();
        take_over(&mut log, &output);
        output.write_all(b"a new line\n").unwrap();
        assert_eq!(
            fs::read_to_string(&log.path).unwrap(),
            "an earlier line\na new line\n"
        );
    }

    #[test]
    fn a_log_that_cannot_be_written_does_not_fail_its_writer() {
        let folder = tempfile::tempdir().unwrap();
        let mut log = log(folder.path(), 100);
        log.file = File::open(&log.path).unwrap();
        log.append(b"a line\n").unwrap_err();
        Output(Some(&Mutex::new(log)))
            .write_all(b"a line\n")
            .unwrap();
    }

    #[test]
    fn a_pipe_is_no_file_to_take_over() {
        let (_reader, output) = io::pipe().unwrap();
        assert!(private_file(output.as_fd()).is_none());
    }
}
