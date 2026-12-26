//! Asks the disk about a folder that a person, a chat or a room names. Whoever asks one
//! that does not answer waits for ever, so each question has a thread of its own, nobody
//! waits for it without a limit, and it is known what hangs. Nothing in Ocean may look at
//! such a folder in another way.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt,
    future::pending,
    hash::Hash,
    io,
    panic::resume_unwind,
    path::{Path, PathBuf},
    sync::{mpsc, Arc, LazyLock, Mutex, MutexGuard, PoisonError},
    thread,
    time::{self, Duration},
};

use tokio::{
    process::Command,
    runtime::{Handle, RuntimeFlavor},
    sync::{oneshot, watch},
    task::{block_in_place, spawn_blocking},
    time::{sleep, timeout, timeout_at, Instant},
};

use crate::on_another_thread;

#[cfg(any(test, feature = "test-observe"))]
pub mod dead_disk;

/// A folder that has said nothing for so long is on a disk that does not answer. One that
/// has to wake up first, or a computer with much to do, needs a few seconds.
pub const PATIENCE: Duration = Duration::from_secs(10);
/// So long somebody waits for all that [`read_in`] reads.
const LONGEST: Duration = Duration::from_secs(30);
/// The same as [`PATIENCE`] for [`ask`]: its folders are only a part of what somebody
/// waits for.
const SHORT_PATIENCE: Duration = Duration::from_secs(3);
/// After so long, the folders that still wait for their turn get as many threads again.
const PAUSE: Duration = Duration::from_millis(200);

/// Where the folder is without links, or `None` when there is no such folder.
type Answer = Option<PathBuf>;

/// The disk was asked and has said nothing for a while.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoAnswer;

impl fmt::Display for NoAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the disk with this folder does not answer")
    }
}

impl std::error::Error for NoAnswer {}

/// A thread waits for what the disk says about this folder.
#[derive(Debug)]
struct Question {
    folder: PathBuf,
    begun: Instant,
    /// Somebody has given up waiting for it.
    hangs: bool,
    /// For everybody who only wants to know where the folder is.
    look: Option<watch::Receiver<Option<Answer>>>,
}

/// The questions without an answer, by a number of their own.
#[derive(Debug, Default)]
struct Open {
    questions: HashMap<u64, Question>,
    last: u64,
}

static OPEN: LazyLock<Mutex<Open>> = LazyLock::new(Mutex::default);

/// Never hold this while the disk is asked.
fn open() -> MutexGuard<'static, Open> {
    lock(&OPEN)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The number of a [`Question`], which ends with this.
struct Asking(u64);

impl Drop for Asking {
    fn drop(&mut self) {
        open().questions.remove(&self.0);
    }
}

impl Open {
    fn add(&mut self, folder: &Path, look: Option<watch::Receiver<Option<Answer>>>) -> Asking {
        self.last += 1;
        let question = Question {
            folder: folder.to_owned(),
            begun: Instant::now(),
            hangs: false,
            look,
        };
        self.questions.insert(self.last, question);
        Asking(self.last)
    }

    fn about<'a>(&'a mut self, folder: &'a Path) -> impl Iterator<Item = &'a mut Question> {
        let questions = self.questions.values_mut();
        questions.filter(move |question| question.folder == folder)
    }

    fn give_up(&mut self, folder: &Path) {
        for question in self.about(folder).filter(|question| !question.hangs) {
            question.hangs = true;
            tracing::warn!(folder = %folder.display(), "{NoAnswer}");
        }
    }
}

/// What the disk says about this folder. It takes as long as the disk does.
pub async fn look_at(folder: &Path) -> Option<PathBuf> {
    loop {
        if let Some(answer) = heard(look(folder).1).await {
            return answer;
        }
        // There was no thread to ask with.
        sleep(Duration::from_secs(1)).await;
    }
}

/// The same for somebody who can go on without it. Only the first to ask a disk that does
/// not answer waits for all of [`PATIENCE`].
pub async fn look_in_time(folder: &Path) -> Result<Option<PathBuf>, NoAnswer> {
    let (begun, look) = look(folder);
    let answer = timeout_at(begun + PATIENCE, heard(look)).await;
    answer.ok().flatten().ok_or_else(|| {
        open().give_up(folder);
        NoAnswer
    })
}

/// `None` when nobody asks any more.
async fn heard(mut look: watch::Receiver<Option<Answer>>) -> Option<Answer> {
    look.wait_for(Option::is_some).await.ok()?.clone()
}

/// Do `work` that reads in this folder on a thread that may wait for it. It gets
/// [`LONGEST`], because a disk can also stop answering in the middle, and a link in the
/// folder can lead to another one.
pub async fn read_in<T: Send + 'static>(
    folder: &Path,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, NoAnswer> {
    look_in_time(folder).await?;
    let work = spawn_blocking(on_another_thread(work));
    match timeout(LONGEST, work).await.map_err(|_| NoAnswer)? {
        Ok(done) => Ok(done),
        Err(error) => match error.try_into_panic() {
            Ok(panic) => resume_unwind(panic),
            // The process ends.
            Err(_) => pending().await,
        },
    }
}

/// Start a program in this folder, if its disk answers.
pub async fn start_in<T: Send + 'static>(
    folder: &Path,
    mut command: Command,
    start: impl FnOnce(&mut Command) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    look_in_time(folder).await.map_err(io::Error::other)?;
    command.current_dir(folder);
    let started = timeout(PATIENCE, start_apart(command, start)).await;
    started.unwrap_or_else(|_| Err(io::Error::other(NoAnswer)))
}

/// Start a program on a thread of its own, which can be lost: its file, or its folder in
/// spite of what was just heard of it, can be on a disk that does not answer. A program
/// that starts when nobody waits for it any more is dropped at once.
pub async fn start_apart<T: Send + 'static>(
    mut command: Command,
    start: impl FnOnce(&mut Command) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let (tell, told) = oneshot::channel();
    let runtime = Handle::current();
    let thread = thread::Builder::new().name("ocean-start".into());
    thread.spawn(move || {
        let _runtime = runtime.enter();
        let _ = tell.send(start(&mut command));
    })?;
    told.await.map_err(io::Error::other)?
}

/// Ask the disk the same about each of these folders. One that does not answer is left out,
/// now and until it does, and holds up no other. This blocks, but not for ever: never call
/// it while you hold what others wait for, such as a store. On an async thread the runtime
/// goes on with another one meanwhile.
pub fn ask<F, T>(
    mut folders: Vec<F>,
    question: impl Fn(&F) -> T + Send + Sync + 'static,
) -> HashMap<F, T>
where
    F: AsRef<Path> + Clone + Eq + Hash + Send + 'static,
    T: Send + 'static,
{
    {
        let mut open = open();
        folders.retain(|folder| !open.about(folder.as_ref()).any(|question| question.hangs));
    }
    let hear = || hear_all(folders, Arc::new(question));
    let runtime = Handle::try_current().map(|runtime| runtime.runtime_flavor());
    match runtime {
        Ok(RuntimeFlavor::MultiThread) => block_in_place(hear),
        _ => hear(),
    }
}

fn hear_all<F, T>(
    folders: Vec<F>,
    question: Arc<impl Fn(&F) -> T + Send + Sync + 'static>,
) -> HashMap<F, T>
where
    F: AsRef<Path> + Clone + Eq + Hash + Send + 'static,
    T: Send + 'static,
{
    let mut found = HashMap::new();
    let mut unheard: HashSet<F> = folders.iter().cloned().collect();
    let waiting = Arc::new(Mutex::new(VecDeque::from(folders)));
    let (tell, told) = mpsc::channel();
    let mut threads = 0;
    // Not Tokio's clock: a test can stop that.
    let mut heard = time::Instant::now();
    let mut help_at = heard;
    while !unheard.is_empty() && heard.elapsed() < SHORT_PATIENCE {
        let now = time::Instant::now();
        if now >= help_at {
            help_at = now + PAUSE;
            let more = lock(&waiting).len().min(threads.max(1));
            let start = |_: &usize| start_asking(&waiting, &question, &tell);
            let started = (0..more).take_while(start).count();
            threads += started;
            if started > 0 {
                heard = now;
            }
            if threads == 0 {
                break;
            }
        }
        let pause = help_at.saturating_duration_since(time::Instant::now());
        if let Ok((folder, answer)) = told.recv_timeout(pause) {
            unheard.remove(&folder);
            found.insert(folder, answer);
            heard = time::Instant::now();
        }
    }
    // Nobody asks for these any more, should a thread come back.
    lock(&waiting).clear();
    for folder in unheard {
        open().give_up(folder.as_ref());
    }
    found
}

/// [`ask`] about one folder.
pub fn ask_one<T: Send + 'static>(
    folder: &Path,
    question: impl Fn(&Path) -> T + Send + Sync + 'static,
) -> Result<T, NoAnswer> {
    let question = move |folder: &PathBuf| question(folder);
    let mut found = ask(vec![folder.to_owned()], question);
    found.remove(folder).ok_or(NoAnswer)
}

/// Ask about one waiting folder after the other, on a new thread. False when there is none
/// to be had.
fn start_asking<F, T>(
    waiting: &Arc<Mutex<VecDeque<F>>>,
    question: &Arc<impl Fn(&F) -> T + Send + Sync + 'static>,
    tell: &mpsc::Sender<(F, T)>,
) -> bool
where
    F: AsRef<Path> + Send + 'static,
    T: Send + 'static,
{
    let (waiting, question, tell) = (waiting.clone(), question.clone(), tell.clone());
    let ask = move || loop {
        let Some(folder) = lock(&waiting).pop_front() else {
            return;
        };
        let answer = {
            let _asking = open().add(folder.as_ref(), None);
            #[cfg(any(test, feature = "test-observe"))]
            dead_disk::wait_for(&folder.as_ref().to_string_lossy());
            question(&folder)
        };
        let _ = tell.send((folder, answer));
    };
    let thread = thread::Builder::new().name("ocean-folders".into());
    let started = thread.spawn(ask);
    started
        .inspect_err(|error| tracing::warn!(%error, "no thread to look at folders with"))
        .is_ok()
}

/// Everybody who only wants to know where a folder is waits for the same thread. With it
/// comes when that began to ask.
fn look(folder: &Path) -> (Instant, watch::Receiver<Option<Answer>>) {
    let mut open = open();
    let mut questions = open.about(folder);
    if let Some(look) = questions.find_map(|it| Some((it.begun, it.look.clone()?))) {
        return look;
    }
    drop(questions);
    let (tell, told) = watch::channel(None);
    let asking = open.add(folder, Some(told.clone()));
    let begun = Instant::now();
    drop(open);
    let asked = folder.to_owned();
    // Not one of the runtime's threads: a process would wait for it when it ends.
    let thread = thread::Builder::new().name("ocean-folder".into());
    let started = thread.spawn(move || {
        let answer = where_is(&asked);
        drop(asking);
        tell.send_replace(Some(answer));
    });
    #[cfg(any(test, feature = "test-observe"))]
    if started.is_ok() {
        dead_disk::stop_the_clock(told.clone());
    }
    // Without a thread the question is gone with what it was to do.
    drop(started);
    (begun, told)
}

fn where_is(folder: &Path) -> Answer {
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
