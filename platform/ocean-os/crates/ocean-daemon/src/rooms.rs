//! The daemon's one way to the room database: one writer and, beside it, readers that
//! wait neither for the writer nor for each other.

use std::{
    fmt::Write as _,
    panic::Location,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
    },
    time::{Duration, Instant},
};

use ocean_store::{RoomReader, RoomWriter};
use tokio::runtime::{Handle, RuntimeFlavor};

use crate::room_wakes::RoomWakes;

/// Readers that stay open while nobody reads.
const IDLE_READERS: usize = 4;
/// Beyond this, whoever wants to read waits until another one is done.
const MOST_READERS: usize = 16;
/// From here on a call is worth a line in the log.
const SLOW: Duration = Duration::from_millis(100);

/// Every clone uses the same database. Closures are synchronous, so nobody holds it
/// across an `.await`; a call from inside a closure can wait for itself forever. No closure
/// looks at a folder either: one whose disk does not answer would keep the writer or a
/// reader for ever, and all rooms with it. Read which folder it is, and look outside.
///
/// Both calls may wait or take long. On the daemon's runtime the other tasks of the
/// thread go on meanwhile on another one.
#[derive(Clone)]
pub(crate) struct Rooms(Arc<Database>);

struct Database {
    writer: Mutex<RoomWriter>,
    /// `None` for a database in memory: the writer's connection reads too.
    readers: Option<Readers>,
    read_times: Times,
    write_times: Times,
    wakes: RoomWakes,
    /// Federation reconnects scheduled since the daemon started.
    federation_reconnects: AtomicU64,
}

impl Rooms {
    pub(crate) fn new(rooms: RoomWriter) -> Self {
        Self(Arc::new(Database {
            readers: rooms.path().map(|path| Readers::of(path.to_owned())),
            writer: Mutex::new(rooms),
            read_times: Times::default(),
            write_times: Times::default(),
            wakes: RoomWakes::default(),
            federation_reconnects: AtomicU64::new(0),
        }))
    }

    /// Everything that the closure reads is from one moment, and every change that was
    /// saved before the call is in it. It is for closures that change nothing, in the
    /// database or anywhere else, on the strength of what they read: only
    /// [`Self::write`] keeps others from changing it meanwhile.
    #[track_caller]
    pub(crate) fn read<T>(&self, f: impl FnOnce(&RoomReader) -> T) -> T {
        let caller = Location::caller();
        let times = &self.0.read_times;
        beside_other_tasks(|| {
            let asked = Instant::now();
            match self.0.readers.as_ref().and_then(Readers::lend) {
                Some(lent) => times.run("read", caller, asked, || at_one_moment(lent.reader(), f)),
                None => {
                    let writer = self.lock();
                    times.run("read", caller, asked, || at_one_moment(&writer, f))
                }
            }
        })
    }

    /// For changes. A check and the change that it guards belong in one closure.
    #[track_caller]
    pub(crate) fn write<T>(&self, f: impl FnOnce(&mut RoomWriter) -> T) -> T {
        let caller = Location::caller();
        beside_other_tasks(|| {
            let asked = Instant::now();
            let mut writer = self.lock();
            self.0
                .write_times
                .run("write", caller, asked, || f(&mut writer))
        })
    }

    /// Tell others here about a change once `write` has returned.
    pub(crate) fn wakes(&self) -> &RoomWakes {
        &self.0.wakes
    }

    /// The bridge to a shared room scheduled a reconnect.
    pub(crate) fn count_federation_reconnect(&self) {
        self.0.federation_reconnects.fetch_add(1, Relaxed);
    }

    /// Reconnect count and database times, for `/metrics`.
    pub(crate) fn render_times(&self, out: &mut String) {
        let _ = writeln!(
            out,
            "# HELP ocean_room_federation_reconnects_total Reconnects the bridge scheduled \
             after a connection to a shared room ended.\n\
             # TYPE ocean_room_federation_reconnects_total counter\n\
             ocean_room_federation_reconnects_total {}",
            self.0.federation_reconnects.load(Relaxed)
        );
        for (metric, help, time) in [
            (
                "ocean_room_database_waiting_seconds",
                "Time that calls waited for the room database.",
                (|times| &times.waited_us) as fn(&Times) -> &AtomicU64,
            ),
            (
                "ocean_room_database_running_seconds",
                "Time that calls used the room database.",
                |times| &times.ran_us,
            ),
        ] {
            let _ = writeln!(out, "# HELP {metric} {help}\n# TYPE {metric} summary");
            for (call, times) in [("read", &self.0.read_times), ("write", &self.0.write_times)] {
                let seconds = time(times).load(Relaxed) as f64 / 1e6;
                let calls = times.calls.load(Relaxed);
                let _ = writeln!(
                    out,
                    "{metric}_sum{{call=\"{call}\"}} {seconds}\n\
                     {metric}_count{{call=\"{call}\"}} {calls}"
                );
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn is_busy(&self) -> bool {
        matches!(
            self.0.writer.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        )
    }

    #[cfg(test)]
    pub(crate) fn reads(&self) -> u64 {
        self.0.read_times.calls.load(Relaxed)
    }

    /// SQLite rolls back what a panic interrupted, so the lock stays usable.
    fn lock(&self) -> MutexGuard<'_, RoomWriter> {
        let mut writer = lock(&self.0.writer);
        if let Err(error) = writer.end_abandoned_transaction() {
            tracing::error!(%error, "an abandoned change of the rooms could not be undone");
        }
        writer
    }
}

/// A thread of the daemon's runtime gives its other tasks to another thread first.
/// Any other runtime or thread has nobody to give them to.
fn beside_other_tasks<T>(f: impl FnOnce() -> T) -> T {
    match Handle::try_current().map(|runtime| runtime.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(f),
        _ => f(),
    }
}

fn at_one_moment<T>(rooms: &RoomReader, f: impl FnOnce(&RoomReader) -> T) -> T {
    let _snapshot = rooms
        .snapshot()
        .inspect_err(|error| tracing::warn!(%error, "rooms are read without a snapshot"))
        .ok();
    f(rooms)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Readers {
    path: PathBuf,
    pool: Mutex<Pool>,
    returned: Condvar,
}

#[derive(Default)]
struct Pool {
    idle: Vec<RoomReader>,
    /// Idle and lent.
    open: usize,
}

impl Readers {
    fn of(path: PathBuf) -> Self {
        Self {
            path,
            pool: Mutex::default(),
            returned: Condvar::new(),
        }
    }

    /// `None` if the file cannot be opened once more; the writer can still read it.
    fn lend(&self) -> Option<LentReader<'_>> {
        let mut pool = lock(&self.pool);
        loop {
            if let Some(reader) = pool.idle.pop() {
                return Some(LentReader {
                    readers: self,
                    reader: Some(reader),
                });
            }
            if pool.open < MOST_READERS {
                pool.open += 1;
                break;
            }
            pool = self
                .returned
                .wait(pool)
                .unwrap_or_else(PoisonError::into_inner);
        }
        drop(pool);
        // Its drop counts it as closed if it could not be opened.
        let lent = LentReader {
            readers: self,
            reader: RoomReader::open(&self.path)
                .inspect_err(|error| tracing::warn!(%error, "no more readers for the rooms"))
                .ok(),
        };
        lent.reader.is_some().then_some(lent)
    }
}

struct LentReader<'a> {
    readers: &'a Readers,
    reader: Option<RoomReader>,
}

impl LentReader<'_> {
    fn reader(&self) -> &RoomReader {
        self.reader
            .as_ref()
            .expect("a reader is lent only if it opened")
    }
}

impl Drop for LentReader<'_> {
    fn drop(&mut self) {
        // One that is still in the middle of a read would show old rooms forever.
        let mut reader = self
            .reader
            .take()
            .filter(|reader| !reader.is_in_transaction());
        let mut pool = lock(&self.readers.pool);
        if pool.idle.len() < IDLE_READERS && reader.is_some() {
            pool.idle.extend(reader.take());
        } else {
            pool.open -= 1;
        }
        drop(pool);
        self.readers.returned.notify_one();
    }
}

#[derive(Default)]
struct Times {
    calls: AtomicU64,
    waited_us: AtomicU64,
    ran_us: AtomicU64,
}

impl Times {
    fn run<T>(
        &self,
        call: &'static str,
        caller: &Location<'_>,
        asked: Instant,
        f: impl FnOnce() -> T,
    ) -> T {
        let begun = Instant::now();
        let waited = begun - asked;
        let result = f();
        let ran = begun.elapsed();
        self.calls.fetch_add(1, Relaxed);
        self.waited_us.fetch_add(waited.as_micros() as u64, Relaxed);
        self.ran_us.fetch_add(ran.as_micros() as u64, Relaxed);
        if waited + ran > SLOW {
            tracing::warn!(
                call,
                %caller,
                waited_ms = waited.as_millis() as u64,
                ran_ms = ran.as_millis() as u64,
                "a slow call of the room database"
            );
        }
        result
    }
}

#[cfg(test)]
mod tests;
