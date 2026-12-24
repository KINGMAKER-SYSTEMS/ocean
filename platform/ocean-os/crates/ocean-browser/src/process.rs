//! The one owner of a Chrome process that Ocean started.

use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStderr, Command, Stdio};
use std::time::Duration;

use tokio::sync::{mpsc, watch};

use crate::error::BrowserError;
use crate::launch::TempProfileDir;

/// How long Chrome may take to quit before it is killed.
#[cfg(unix)]
const QUIT_TIME: Duration = Duration::from_secs(2);

/// How long Chrome may take to open its DevTools socket.
const START_TIME: Duration = Duration::from_secs(20);

/// A Chrome that Ocean started, with its private profile if it has one.
///
/// Dropping it ends Chrome: it is asked to quit, killed with its helpers when
/// [`QUIT_TIME`] is over, reaped, and then the private profile is deleted. That
/// happens on a thread of its own, so it needs no async runtime and only those
/// who wait for [`ChromeProcess::ended`] are held up.
pub(crate) struct ChromeProcess {
    running: Option<Running>,
    ended: watch::Receiver<()>,
}

/// The fields are dropped in this order, after Chrome is gone.
struct Running {
    chrome: Child,
    _profile: Option<TempProfileDir>,
    /// Tells everybody who waits that nothing is left.
    _ended: watch::Sender<()>,
}

impl ChromeProcess {
    /// Start Chrome in a process group of its own, so that its helpers can be
    /// ended with it. Also returns what Chrome says on stderr, line by line.
    pub(crate) fn start(
        mut command: Command,
        profile: Option<TempProfileDir>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<String>), BrowserError> {
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut chrome = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| {
                BrowserError::Launch(format!("{}: {error}", command.get_program().display()))
            })?;
        let stderr = chrome.stderr.take().expect("stderr is a pipe");
        let (sender, ended) = watch::channel(());
        let process = Self {
            running: Some(Running {
                chrome,
                _profile: profile,
                _ended: sender,
            }),
            ended,
        };
        Ok((process, read_lines(stderr)?))
    }

    /// Closed as soon as Chrome is gone and its private profile is deleted.
    pub(crate) fn ended(&self) -> watch::Receiver<()> {
        self.ended.clone()
    }

    /// End Chrome and wait until that is done.
    pub(crate) async fn end(self) {
        let mut ended = self.ended();
        drop(self);
        let _ = ended.changed().await;
    }
}

impl Drop for ChromeProcess {
    fn drop(&mut self) {
        let Some(running) = self.running.take() else {
            return;
        };
        // Asked right here, so Chrome quits even if Ocean is about to exit.
        running.ask_to_quit();
        // When no thread can be started, the closure and with it `running` is
        // dropped by this call, which does the same work here.
        let _ = std::thread::Builder::new()
            .name("chrome-end".into())
            .spawn(move || drop(running));
    }
}

/// Read a pipe to its end, also when nobody wants the lines any more: Chrome
/// must never block on a full pipe or write to a closed one.
fn read_lines(pipe: ChildStderr) -> Result<mpsc::UnboundedReceiver<String>, BrowserError> {
    let (sender, lines) = mpsc::unbounded_channel();
    std::thread::Builder::new()
        .name("chrome-stderr".into())
        .spawn(move || {
            let mut pipe = BufReader::new(pipe);
            let mut line = Vec::new();
            while pipe.read_until(b'\n', &mut line).is_ok_and(|size| size > 0) {
                let _ = sender.send(String::from_utf8_lossy(&line).into_owned());
                line.clear();
            }
        })
        .map_err(|error| BrowserError::Launch(error.to_string()))?;
    Ok(lines)
}

/// Wait until Chrome says where its DevTools socket is.
pub(crate) async fn devtools_url(
    mut stderr: mpsc::UnboundedReceiver<String>,
) -> Result<String, BrowserError> {
    let mut said = String::new();
    let url = tokio::time::timeout(START_TIME, async {
        while let Some(line) = stderr.recv().await {
            if let Some((_, url)) = line.split_once("DevTools listening on ") {
                return Some(url.trim().to_string());
            }
            said.push_str(&line);
        }
        None
    })
    .await;
    let reason = match url {
        Ok(Some(url)) => return Ok(url),
        Ok(None) => "it ended before DevTools was ready",
        Err(_) => "DevTools was not ready in time",
    };
    Err(BrowserError::Launch(format!("{reason}: {}", said.trim())))
}

#[cfg(unix)]
impl Running {
    fn pid(&self) -> libc::pid_t {
        self.chrome.id() as libc::pid_t
    }

    /// Whether Chrome has ended. This leaves it unreaped, and until it is reaped
    /// neither its number nor that of its group can be given to another program.
    /// An error means it is not our child, so its number proves nothing.
    fn has_ended(&self) -> std::io::Result<bool> {
        let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
        // SAFETY: `info` is writable storage of the right type.
        let status = unsafe {
            libc::waitid(
                libc::P_PID,
                self.pid() as libc::id_t,
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if status != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: waitid succeeded; it leaves the zeroed number while Chrome runs.
        Ok(unsafe { info.assume_init().si_pid() } != 0)
    }

    fn ask_to_quit(&self) {
        if matches!(self.has_ended(), Ok(false)) {
            // SAFETY: Chrome is our unreaped child, so the number is still its own.
            unsafe { libc::kill(self.pid(), libc::SIGTERM) };
        }
    }
}

#[cfg(unix)]
impl Drop for Running {
    fn drop(&mut self) {
        let asked = std::time::Instant::now();
        let ours = loop {
            match self.has_ended() {
                Ok(false) if asked.elapsed() < QUIT_TIME => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                ended => break ended.is_ok(),
            }
        };
        if ours {
            // SAFETY: Chrome leads this group and is not reaped yet, so nobody
            // else's group can have the number.
            unsafe { libc::kill(-self.pid(), libc::SIGKILL) };
        }
        let _ = self.chrome.wait();
    }
}

#[cfg(not(unix))]
impl Running {
    /// There is no signal for this here: Chrome is killed at once.
    fn ask_to_quit(&self) {}
}

#[cfg(not(unix))]
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.chrome.kill();
        let _ = self.chrome.wait();
    }
}
