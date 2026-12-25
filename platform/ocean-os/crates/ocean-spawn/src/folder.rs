//! Asks the disk about a folder. Whoever asks one that does not answer waits for ever,
//! so each question has a thread of its own, and nobody else is lost with it.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, MutexGuard, PoisonError},
    thread,
    time::Duration,
};

use tokio::{
    sync::watch,
    time::{sleep, timeout_at, Instant},
};

#[cfg(any(test, feature = "test-observe"))]
pub mod dead_disk;

/// A folder that has said nothing for so long is on a disk that does not answer. One that
/// has to wake up first, or a computer with much to do, needs a few seconds.
pub const PATIENCE: Duration = Duration::from_secs(10);

/// Where the folder is without links, or `None` when there is no such folder.
type Answer = Option<PathBuf>;

/// The disk was asked and has said nothing for [`PATIENCE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoAnswer;

/// A thread asks about this folder. Everybody who wants to know waits for the same one.
#[derive(Clone)]
struct Look {
    begun: Instant,
    told: watch::Receiver<Option<Answer>>,
}

static LOOKS: LazyLock<Mutex<HashMap<PathBuf, Look>>> = LazyLock::new(Mutex::default);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the disk says about this folder. It takes as long as the disk does.
pub async fn look_at(folder: &Path) -> Option<PathBuf> {
    loop {
        if let Some(answer) = look(folder).answer().await {
            return answer;
        }
        // There was no thread to ask with.
        sleep(Duration::from_secs(1)).await;
    }
}

/// The same for somebody who can go on without it. Only the first to ask a disk that does
/// not answer waits for all of [`PATIENCE`].
pub async fn look_in_time(folder: &Path) -> Result<Option<PathBuf>, NoAnswer> {
    let look = look(folder);
    let answer = timeout_at(look.begun + PATIENCE, look.answer()).await;
    answer.ok().flatten().ok_or(NoAnswer)
}

impl Look {
    /// `None` when nobody asks any more.
    async fn answer(mut self) -> Option<Answer> {
        let told = self.told.wait_for(Option::is_some).await;
        told.ok()?.clone()
    }
}

fn look(folder: &Path) -> Look {
    let mut looks = lock(&LOOKS);
    if let Some(look) = looks.get(folder) {
        return look.clone();
    }
    let (tell, told) = watch::channel(None);
    let look = Look {
        begun: Instant::now(),
        told,
    };
    let asked = folder.to_owned();
    let ask = move || {
        let answer = ask(&asked);
        lock(&LOOKS).remove(&asked);
        tell.send_replace(Some(answer));
    };
    // Not one of the runtime's threads: a process would wait for it when it ends.
    let thread = thread::Builder::new().name("ocean-folder".into());
    if thread.spawn(ask).is_ok() {
        looks.insert(folder.to_owned(), look.clone());
        #[cfg(any(test, feature = "test-observe"))]
        dead_disk::stop_the_clock(look.told.clone());
    }
    look
}

fn ask(folder: &Path) -> Answer {
    #[cfg(any(test, feature = "test-observe"))]
    dead_disk::wait_for(&folder.to_string_lossy());
    reach_the_disk(folder);
    let real = folder.canonicalize().ok()?;
    real.is_dir().then_some(real)
}

/// Ask what the disk has to say itself. The system answers for a network disk that is gone
/// whatever it still knows: the attributes of a folder for half a minute, and Linux from
/// version 4 of NFS on also what is in it, but never how full the disk is.
fn reach_the_disk(folder: &Path) {
    if let Ok(mut entries) = folder.read_dir() {
        entries.next();
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let Ok(path) = std::ffi::CString::new(folder.as_os_str().as_bytes()) else {
            return;
        };
        let mut room = std::mem::MaybeUninit::uninit();
        // SAFETY: the path ends with a zero, and the system writes to `room` alone, which
        // nobody reads.
        unsafe { libc::statvfs(path.as_ptr(), room.as_mut_ptr()) };
    }
}

#[cfg(test)]
mod tests;
