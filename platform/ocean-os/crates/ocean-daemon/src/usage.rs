//! Saves a row for each request to a model in `usage.db`, and answers what they add up
//! to and what is left of each login's limits.
//!
//! One thread writes, several times a second. Whoever sends a request puts its row in
//! a queue and goes on: a full queue or a disk that takes no row costs that row, never
//! time or a turn. What was lost is counted in `/health`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::time::{Duration, Instant};

use ocean_agent_sdk::{AgentSessionId, AgentTurnId};
use ocean_core::usage::{Asker, ModelRequest, Purpose};
use ocean_protocol::MeterSink;
use ocean_store::UsageDatabase;
use tokio::sync::oneshot;

/// The level of this in `/health` (`usage_rows`): `1` when `GET /v1/usage` and
/// `GET /v1/limits` answer.
pub(crate) const LEVEL: u32 = 1;
const FILE_NAME: &str = "usage.db";
/// How many rows wait at most.
const QUEUE: usize = 4_096;
const SAVE_EVERY: Duration = Duration::from_millis(250);
/// How long the end of the daemon waits for the last rows.
const LAST_ROWS: Duration = Duration::from_secs(2);
/// In `problems` of `/health` while the last save failed.
const NOT_SAVED: &str = "usage-not-saved";

/// How the saving goes, for `/health`.
struct Health {
    failing: AtomicBool,
    lost: AtomicU64,
}

impl Health {
    const fn new() -> Self {
        Self {
            failing: AtomicBool::new(false),
            lost: AtomicU64::new(0),
        }
    }
}

static HEALTH: Health = Health::new();

pub(crate) fn problem() -> Option<String> {
    HEALTH.failing.load(Relaxed).then(|| NOT_SAVED.to_owned())
}

/// How many rows were not saved since the daemon started.
pub(crate) fn rows_lost() -> u64 {
    HEALTH.lost.load(Relaxed)
}

/// A request that belongs to a turn without being one of its rounds.
pub(crate) fn about_turn(purpose: Purpose, session: AgentSessionId, turn: AgentTurnId) -> Asker {
    Asker {
        session: Some(session.to_string()),
        turn: Some(turn.to_string()),
        ..Asker::new(purpose)
    }
}

enum Message {
    Row(Box<ModelRequest>),
    /// Save what came before now, and say so.
    Flush(oneshot::Sender<()>),
}

/// The queue of the writer.
pub(crate) struct Usage {
    queue: SyncSender<Message>,
    health: &'static Health,
}

impl Usage {
    pub(crate) fn start(config_dir: &Path) -> Self {
        Self::start_at(config_dir.join(FILE_NAME), &HEALTH)
    }

    fn start_at(path: PathBuf, health: &'static Health) -> Self {
        let (queue, messages) = sync_channel(QUEUE);
        let writer = Writer {
            path,
            health,
            database: None,
        };
        let thread = std::thread::Builder::new().name("usage".into());
        // Without the thread nobody holds the other end, so each row counts as lost.
        if let Err(error) = thread.spawn(move || writer.run(&messages)) {
            tracing::warn!(%error, "what requests use is not saved");
            health.failing.store(true, Relaxed);
        }
        Self { queue, health }
    }

    pub(crate) fn sink(&self) -> MeterSink {
        let (queue, health) = (self.queue.clone(), self.health);
        MeterSink::new(move |row| {
            if queue.try_send(Message::Row(Box::new(row))).is_err() {
                health.lost.fetch_add(1, Relaxed);
            }
        })
    }

    /// Give the rows that wait a moment to be saved.
    pub(crate) async fn finish(self) {
        let (saved, wait) = oneshot::channel();
        let sent = self.queue.try_send(Message::Flush(saved)).is_ok();
        if !sent || !matches!(tokio::time::timeout(LAST_ROWS, wait).await, Ok(Ok(()))) {
            tracing::warn!("the last requests are missing in usage.db");
        }
    }
}

struct Writer {
    path: PathBuf,
    health: &'static Health,
    /// Closed after a failure, so that the next save starts anew.
    database: Option<UsageDatabase>,
}

impl Writer {
    fn run(mut self, messages: &Receiver<Message>) {
        // Shows a file that cannot be used before a request needs it.
        self.save(vec![]);
        while let Ok(first) = messages.recv() {
            let until = Instant::now() + SAVE_EVERY;
            let (mut rows, mut flushed) = (vec![], None);
            let mut next = Some(first);
            while let Some(message) = next {
                match message {
                    Message::Row(row) => rows.push(*row),
                    Message::Flush(saved) => {
                        flushed = Some(saved);
                        break;
                    }
                }
                let left = until.saturating_duration_since(Instant::now());
                next = messages.recv_timeout(left).ok();
            }
            self.save(rows);
            if let Some(flushed) = flushed {
                let _ = flushed.send(());
            }
        }
    }

    fn save(&mut self, mut rows: Vec<ModelRequest>) {
        for row in &mut rows {
            row.cost = ocean_providers::list_cost(row);
        }
        let result = self.write(&rows);
        let failing = result.is_err();
        let failed_before = self.health.failing.swap(failing, Relaxed);
        if let Err(error) = result {
            self.database = None;
            self.health.lost.fetch_add(rows.len() as u64, Relaxed);
            if !failed_before {
                tracing::warn!(%error, "usage.db cannot be written; turns go on without it");
            }
        }
    }

    fn write(&mut self, rows: &[ModelRequest]) -> anyhow::Result<()> {
        let database = match &mut self.database {
            Some(database) => database,
            closed => closed.insert(UsageDatabase::open(&self.path)?),
        };
        database.save(rows, ocean_protocol::now_ms())
    }
}

mod programs;
mod routes;
pub(crate) use routes::{limits, usage};

#[cfg(test)]
mod tests;
