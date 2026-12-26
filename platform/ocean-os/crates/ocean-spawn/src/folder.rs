//! Asks the disk about a folder that a person, a chat or a room names. Whoever asks one
//! that does not answer waits for ever, so each question has a thread of its own, nobody
//! waits for it without a limit, and it is known what hangs. Nothing in Ocean may look at
//! such a folder in another way.

use std::{
    any::TypeId,
    collections::{HashMap, HashSet, VecDeque},
    fmt,
    hash::{DefaultHasher, Hash, Hasher as _},
    io,
    panic::{catch_unwind, resume_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{mpsc, Arc, LazyLock, Mutex, MutexGuard, PoisonError},
    thread,
    time::{self, Duration},
};

use tokio::{
    process::Command,
    runtime::{Handle, RuntimeFlavor},
    sync::{oneshot, watch},
    task::block_in_place,
    time::{sleep, timeout, timeout_at, Instant},
};

use crate::on_another_thread;

#[cfg(any(test, feature = "test-observe"))]
pub mod dead_disk;

/// A folder that has said nothing for so long is on a disk that does not answer. One that
/// has to wake up first, or a computer with much to do, needs a few seconds.
pub const PATIENCE: Duration = Duration::from_secs(10);
/// So long somebody waits for all that [`read_about`] reads. After that it hangs.
const LONGEST: Duration = Duration::from_secs(30);
/// The same as [`PATIENCE`] for [`ask`]: its folders are only a part of what somebody
/// waits for. Whoever decides something for want of an answer asks [`look_in_time`] first.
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
    /// Somebody has waited so long for it and given up.
    given_up: Option<Duration>,
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    /// Where the folder is. Everybody who only wants to know that waits for the same one.
    Look(watch::Receiver<Option<Answer>>),
    /// What somebody [`ask`]s.
    Other,
    /// What [`read_about`] does: a number for the type of the work and what it is about. The
    /// folder itself has answered.
    Reading(u64),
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
    fn add(&mut self, folder: &Path, kind: Kind) -> Asking {
        self.last += 1;
        let question = Question {
            folder: folder.to_owned(),
            begun: Instant::now(),
            given_up: None,
            kind,
        };
        self.questions.insert(self.last, question);
        Asking(self.last)
    }

    fn about<'a>(&'a mut self, folder: &'a Path) -> impl Iterator<Item = &'a mut Question> {
        let questions = self.questions.values_mut();
        questions.filter(move |question| question.folder == folder)
    }

    /// `None` while the same work in this folder hangs: each time costs one more thread.
    fn add_reading(&mut self, folder: &Path, work: u64) -> Option<Asking> {
        let is_same = |kind: &Kind| matches!(kind, Kind::Reading(other) if *other == work);
        let mut same = self
            .about(folder)
            .filter(|question| is_same(&question.kind));
        let hangs = same.any(|question| question.begun.elapsed() >= LONGEST);
        drop(same);
        (!hangs).then(|| self.add(folder, Kind::Reading(work)))
    }

    fn give_up(&mut self, folder: &Path, after: Duration) {
        for question in self.about(folder) {
            if question.given_up.is_none() {
                tracing::warn!(folder = %folder.display(), "{NoAnswer}");
            }
            question.given_up = question.given_up.max(Some(after));
        }
    }

    /// Whether somebody who would wait for `patience` need not even begin.
    fn hangs(&mut self, folder: &Path, patience: Duration) -> bool {
        self.about(folder).any(|question| {
            let is_past = |after| after >= patience || question.begun.elapsed() >= patience;
            !matches!(question.kind, Kind::Reading(_)) && question.given_up.is_some_and(is_past)
        })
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
        open().give_up(folder, PATIENCE);
        NoAnswer
    })
}

/// `None` when nobody asks any more.
async fn heard(mut look: watch::Receiver<Option<Answer>>) -> Option<Answer> {
    look.wait_for(Option::is_some).await.ok()?.clone()
}

/// Whether the disk with this file or folder answers, be it there or not. The folder around
/// it comes first, so that the next file there is known to hang.
pub async fn reach(path: &Path) -> Result<(), NoAnswer> {
    for place in path.parent().into_iter().chain([path]) {
        look_in_time(place).await?;
    }
    Ok(())
}

/// [`read_about`] for work that depends on nothing but the folder.
pub async fn read_in<T: Send + 'static>(
    folder: &Path,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, NoAnswer> {
    read_about(folder, (), work).await
}

/// Do `work` that reads in this folder on a thread that may wait for it. It gets
/// [`LONGEST`], because a disk can also stop answering in the middle, and a link in the
/// folder can lead to another one. After that the same work does not begin there again
/// until it has ended. The same is only what is `about` the same: one file or one chat that
/// hangs takes nothing away from the others in the folder. For a file that somebody names,
/// await [`reach`] first.
pub async fn read_about<T: Send + 'static, W: FnOnce() -> T + Send + 'static>(
    folder: &Path,
    about: impl Hash,
    work: W,
) -> Result<T, NoAnswer> {
    look_in_time(folder).await?;
    let mut same = DefaultHasher::new();
    (TypeId::of::<W>(), about).hash(&mut same);
    let asking = open().add_reading(folder, same.finish());
    let asking = asking.ok_or(NoAnswer)?;
    #[cfg(any(test, feature = "test-observe"))]
    let number = asking.0;
    let reading = on_a_thread("ocean-read", move || {
        let _asking = asking;
        work()
    });
    #[cfg(any(test, feature = "test-observe"))]
    dead_disk::stop_the_clock(move || open().questions.contains_key(&number));
    let read = timeout(LONGEST, reading).await;
    let read = read.map_err(io::Error::from).and_then(|done| done);
    read.map_err(|error| {
        tracing::warn!(folder = %folder.display(), %error, "it could not be read");
        NoAnswer
    })
}

/// Start a program in this folder, if its disk answers.
pub async fn start_in<T: Send + 'static>(
    folder: &Path,
    mut command: Command,
    start: impl FnOnce(&mut Command) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    look_in_time(folder).await.map_err(io::Error::other)?;
    command.current_dir(folder);
    let started = timeout(PATIENCE, start_on_a_thread(command, start)).await;
    started.unwrap_or_else(|_| Err(io::Error::other(NoAnswer)))
}

/// Start a program on a thread of its own: its file, or its folder in spite of what was
/// just heard of it, can be on a disk that does not answer. A program that starts when
/// nobody waits for it any more is dropped at once.
pub async fn start_on_a_thread<T: Send + 'static>(
    mut command: Command,
    start: impl FnOnce(&mut Command) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    on_a_thread("ocean-start", move || start(&mut command)).await?
}

/// Do `work` on a new thread, which can be lost. The runtime has only so many for work that
/// waits, and does not end before they do. An error when there is no thread to be had.
async fn on_a_thread<T: Send + 'static>(
    name: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> io::Result<T> {
    let (tell, told) = oneshot::channel();
    let runtime = Handle::current();
    let work = on_another_thread(work);
    let thread = thread::Builder::new().name(name.into());
    thread.spawn(move || {
        let _runtime = runtime.enter();
        let _ = tell.send(catch_unwind(AssertUnwindSafe(work)));
    })?;
    let done = told.await.map_err(io::Error::other)?;
    Ok(done.unwrap_or_else(|panic| resume_unwind(panic)))
}

/// Ask the disk the same about each of these folders. One that does not answer is left out,
/// now and until it does, and holds up no other. This blocks, but not for ever: never call
/// it while you hold what others wait for, such as a store. On an async thread the runtime
/// goes on with another one meanwhile.
pub fn ask<F, T>(
    folders: Vec<F>,
    question: impl Fn(&F) -> T + Send + Sync + 'static,
) -> HashMap<F, T>
where
    F: AsRef<Path> + Clone + Eq + Hash + Send + 'static,
    T: Send + 'static,
{
    ask_for(SHORT_PATIENCE, folders, question)
}

fn ask_for<F, T>(
    patience: Duration,
    mut folders: Vec<F>,
    question: impl Fn(&F) -> T + Send + Sync + 'static,
) -> HashMap<F, T>
where
    F: AsRef<Path> + Clone + Eq + Hash + Send + 'static,
    T: Send + 'static,
{
    {
        let mut open = open();
        folders.retain(|folder| !open.hangs(folder.as_ref(), patience));
    }
    let hear = || hear_all(patience, folders, Arc::new(question));
    let runtime = Handle::try_current().map(|runtime| runtime.runtime_flavor());
    match runtime {
        Ok(RuntimeFlavor::MultiThread) => block_in_place(hear),
        _ => hear(),
    }
}

fn hear_all<F, T>(
    patience: Duration,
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
    while !unheard.is_empty() && heard.elapsed() < patience {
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
        open().give_up(folder.as_ref(), patience);
    }
    found
}

/// [`ask`] about files, with all of [`PATIENCE`]: what is said of a chat without them can
/// stay for good. The folders around them come first, so that all files in one that does
/// not answer cost a single thread.
pub fn ask_about_files<T: Send + 'static>(
    files: Vec<PathBuf>,
    question: impl Fn(&Path) -> T + Send + Sync + 'static,
) -> HashMap<PathBuf, T> {
    ask_for_files(PATIENCE, files, question)
}

/// The same about one file, for somebody who goes on without it as soon as [`ask`] does.
pub fn ask_about_file<T: Send + 'static>(
    file: PathBuf,
    question: impl Fn(&Path) -> T + Send + Sync + 'static,
) -> Result<T, NoAnswer> {
    let found = ask_for_files(SHORT_PATIENCE, vec![file], question);
    found.into_values().next().ok_or(NoAnswer)
}

fn ask_for_files<T: Send + 'static>(
    patience: Duration,
    mut files: Vec<PathBuf>,
    question: impl Fn(&Path) -> T + Send + Sync + 'static,
) -> HashMap<PathBuf, T> {
    let folders: HashSet<&Path> = files.iter().filter_map(|file| file.parent()).collect();
    let folders = folders.into_iter().map(Path::to_owned).collect();
    let heard = ask_for(patience, folders, |folder: &PathBuf| reach_the_disk(folder));
    let is_heard = |file: &PathBuf| file.parent().is_none_or(|at| heard.contains_key(at));
    files.retain(is_heard);
    ask_for(patience, files, move |file: &PathBuf| question(file))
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
            let _asking = open().add(folder.as_ref(), Kind::Other);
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
    let looks = questions.find_map(|question| match &question.kind {
        Kind::Look(told) => Some((question.begun, told.clone())),
        _ => None,
    });
    if let Some(look) = looks {
        return look;
    }
    drop(questions);
    let (tell, told) = watch::channel(None);
    let asking = open.add(folder, Kind::Look(told.clone()));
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
        let told = told.clone();
        dead_disk::stop_the_clock(move || told.has_changed().is_ok() && told.borrow().is_none());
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
fn reach_the_disk(path: &Path) {
    if let Ok(mut entries) = path.read_dir() {
        entries.next();
    }
    // One that is not there gets no answer, but the folder does in which it would be.
    #[cfg(unix)]
    let _ = path.ancestors().any(says_how_full_it_is);
}

#[cfg(unix)]
fn says_how_full_it_is(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut room = std::mem::MaybeUninit::uninit();
    // SAFETY: the path ends with a zero, and the system writes to `room` alone, which
    // nobody reads.
    unsafe { libc::statvfs(path.as_ptr(), room.as_mut_ptr()) == 0 }
}

#[cfg(test)]
mod tests;
