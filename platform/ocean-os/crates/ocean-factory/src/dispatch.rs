use crate::placement::{select_node, NodeAdvertisement};
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use ocean_store::{FactoryJob, SqliteRoomStore};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    Done,
    Failed,
    Unavailable,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunResult {
    pub outcome: RunOutcome,
    pub summary: String,
}

/// Implementations authenticate peers and enforce room/repository policy before execution.
#[async_trait]
pub trait Transport: Send + Sync {
    async fn advertisements(&self) -> Result<Vec<NodeAdvertisement>>;
    async fn run(&self, node: &NodeAdvertisement, job: &FactoryJob) -> Result<RunResult>;
}
#[derive(Debug, PartialEq, Eq)]
pub enum DispatchOutcome {
    Idle,
    NoCapacity,
    Contended,
    Settled(String),
    Uncertain(String),
}

/// Transport failure after a claim is uncertain, never an implicit retry. A
/// remote node may have accepted work before its response was lost.
pub async fn dispatch_one(
    store: &Mutex<SqliteRoomStore>,
    transport: &dyn Transport,
    minimum_free_gb: u64,
) -> Result<DispatchOutcome> {
    let (outcome, _) =
        dispatch_one_excluding(store, transport, minimum_free_gb, &HashSet::new()).await?;
    Ok(outcome)
}

// The second return value is true only when the selected worker definitively
// did not start. The host uses that fact to try other jobs before retrying it.
async fn dispatch_one_excluding(
    store: &Mutex<SqliteRoomStore>,
    transport: &dyn Transport,
    minimum_free_gb: u64,
    excluded: &HashSet<String>,
) -> Result<(DispatchOutcome, bool)> {
    let jobs = store
        .lock()
        .map_err(|_| anyhow!("factory store poisoned"))?
        .queued_factory_jobs()?
        .into_iter()
        .filter(|job| !excluded.contains(&job.id))
        .collect::<Vec<_>>();
    if jobs.is_empty() {
        return Ok((DispatchOutcome::Idle, false));
    }
    let nodes = transport.advertisements().await?;
    // An unavailable harness must not block later jobs for which there is
    // capacity. Preserve FIFO order among jobs that can actually be placed.
    let Some((job, node)) = jobs
        .into_iter()
        .find_map(|job| select_node(&nodes, &job.harness, minimum_free_gb).map(|node| (job, node)))
    else {
        return Ok((DispatchOutcome::NoCapacity, false));
    };
    if !store
        .lock()
        .map_err(|_| anyhow!("factory store poisoned"))?
        .claim_factory_job(&job.id, &node.node_id)?
    {
        return Ok((DispatchOutcome::Contended, false));
    }
    let claimed = store
        .lock()
        .map_err(|_| anyhow!("factory store poisoned"))?
        .factory_job(&job.id)?
        .ok_or_else(|| anyhow!("claimed job missing"))?;
    let result = match transport.run(node, &claimed).await {
        Ok(result) => result,
        Err(_) => return Ok((DispatchOutcome::Uncertain(job.id), false)),
    };
    // A launched worker may have completed even if its response is invalid.
    // Hold this claim without letting one malformed peer stop unrelated work.
    // The store independently enforces the bound for every settlement caller.
    if result.summary.len() > ocean_store::MAX_FACTORY_RESULT_BYTES {
        return Ok((DispatchOutcome::Uncertain(job.id), false));
    }
    let outcome = match result.outcome {
        RunOutcome::Done => "done",
        RunOutcome::Failed => "failed",
        RunOutcome::Unavailable => "unavailable",
    };
    if !store
        .lock()
        .map_err(|_| anyhow!("factory store poisoned"))?
        .settle_factory_job(&job.id, &node.node_id, outcome, &result.summary)?
    {
        return Err(anyhow!("factory claim changed before settlement"));
    }
    Ok((
        DispatchOutcome::Settled(job.id),
        result.outcome == RunOutcome::Unavailable,
    ))
}

/// Serial host loop. The caller owns exactly one loop for a store and must
/// supply an authenticated transport and a confined worker implementation.
/// Cancelling while a run is in flight leaves its durable claim untouched:
/// the remote may have started, so a restart must not replay that work.
/// A definitive unavailable result is retried no sooner than five seconds
/// in this process so other queued jobs can run; restart resets that cooldown.
/// Store/transport setup errors stop the loop; the host must surface them.
pub async fn dispatch_loop(
    store: &Mutex<SqliteRoomStore>,
    transport: &dyn Transport,
    minimum_free_gb: u64,
    poll_interval: std::time::Duration,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    if poll_interval.is_zero() {
        return Err(anyhow!("factory poll interval must be positive"));
    }
    let mut ticks = tokio::time::interval(poll_interval);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut unavailable = HashMap::new();
    loop {
        tokio::select! {
            biased;
            _ = shutdown.wait_for(|stopping| *stopping) => return Ok(()),
            _ = ticks.tick() => {}
        }
        unavailable.retain(|_, retry_at| *retry_at > std::time::Instant::now());
        let excluded: HashSet<_> = unavailable.keys().cloned().collect();
        tokio::select! {
            biased;
            _ = shutdown.wait_for(|stopping| *stopping) => return Ok(()),
            result = dispatch_one_excluding(store, transport, minimum_free_gb, &excluded) => {
                let (outcome, did_not_start) = result?;
                match outcome {
                    DispatchOutcome::Settled(id) if did_not_start => {
                        unavailable.insert(id, std::time::Instant::now() + std::time::Duration::from_secs(5));
                    }
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use ocean_core::{RoomKey, RoomMessageKind, RoomParticipantKind};
    use ocean_store::{NewFactoryJob, RoomStore};
    use std::collections::{HashMap, HashSet};

    struct Peer {
        fail: bool,
    }
    #[async_trait]
    impl Transport for Peer {
        async fn advertisements(&self) -> Result<Vec<NodeAdvertisement>> {
            Ok(vec![NodeAdvertisement {
                node_id: "remote".into(),
                free_gb: 30,
                slots: HashMap::from([("ocean".into(), 1)]),
                healthy: HashSet::from(["ocean".into()]),
            }])
        }
        async fn run(&self, node: &NodeAdvertisement, job: &FactoryJob) -> Result<RunResult> {
            assert_eq!(node.node_id, "remote");
            assert_eq!(job.assigned_node.as_deref(), Some("remote"));
            assert_eq!(job.prompt, "fix test");
            if self.fail {
                return Err(anyhow!("lost response"));
            }
            Ok(RunResult {
                outcome: RunOutcome::Done,
                summary: "finished remotely".into(),
            })
        }
    }
    fn store() -> Mutex<SqliteRoomStore> {
        let mut db = SqliteRoomStore::open_in_memory().unwrap();
        let room = RoomKey::new("room");
        db.create(room.clone(), "room", None, Utc::now()).unwrap();
        let message = db
            .append_message(
                &room,
                "alice",
                RoomParticipantKind::Human,
                RoomMessageKind::Message,
                "fix test",
                Utc::now(),
            )
            .unwrap();
        db.create_factory_job(&NewFactoryJob {
            id: "job".into(),
            room_id: "room".into(),
            message_seq: message.seq as i64,
            repo: "org/repo".into(),
            harness: "ocean".into(),
        })
        .unwrap();
        Mutex::new(db)
    }
    #[tokio::test]
    async fn dispatches_to_remote_capacity_and_records_result() {
        let db = store();
        assert_eq!(
            dispatch_one(&db, &Peer { fail: false }, 10).await.unwrap(),
            DispatchOutcome::Settled("job".into())
        );
        let job = db.lock().unwrap().factory_job("job").unwrap().unwrap();
        assert_eq!(job.state, "done");
        assert_eq!(job.assigned_node.as_deref(), Some("remote"));
        assert_eq!(job.result.as_deref(), Some("finished remotely"));
        assert_eq!(
            dispatch_one(&db, &Peer { fail: false }, 10).await.unwrap(),
            DispatchOutcome::Idle
        );
    }
    #[tokio::test]
    async fn lost_remote_reply_is_not_retried() {
        let db = store();
        assert_eq!(
            dispatch_one(&db, &Peer { fail: true }, 10).await.unwrap(),
            DispatchOutcome::Uncertain("job".into())
        );
        assert_eq!(
            dispatch_one(&db, &Peer { fail: false }, 10).await.unwrap(),
            DispatchOutcome::Idle
        );
        assert_eq!(
            db.lock()
                .unwrap()
                .factory_job("job")
                .unwrap()
                .unwrap()
                .state,
            "running"
        );
    }
    #[tokio::test]
    async fn missing_harness_capacity_does_not_starve_later_jobs() {
        let mut store = SqliteRoomStore::open_in_memory().unwrap();
        let room = RoomKey::new("room");
        store
            .create(room.clone(), "room", None, Utc::now())
            .unwrap();
        for (id, harness) in [("blocked", "cursor"), ("runnable", "ocean")] {
            let message = store
                .append_message(
                    &room,
                    "alice",
                    RoomParticipantKind::Human,
                    RoomMessageKind::Message,
                    "fix test",
                    Utc::now(),
                )
                .unwrap();
            store
                .create_factory_job(&NewFactoryJob {
                    id: id.into(),
                    room_id: "room".into(),
                    message_seq: message.seq as i64,
                    repo: "org/repo".into(),
                    harness: harness.into(),
                })
                .unwrap();
        }
        let db = Mutex::new(store);
        assert_eq!(
            dispatch_one(&db, &Peer { fail: false }, 10).await.unwrap(),
            DispatchOutcome::Settled("runnable".into())
        );
        assert_eq!(
            db.lock()
                .unwrap()
                .factory_job("blocked")
                .unwrap()
                .unwrap()
                .state,
            "queued"
        );
    }

    #[tokio::test]
    async fn stopping_host_with_inflight_work_preserves_claim() {
        use std::sync::Arc;
        struct SlowPeer(Arc<tokio::sync::Notify>);
        #[async_trait]
        impl Transport for SlowPeer {
            async fn advertisements(&self) -> Result<Vec<NodeAdvertisement>> {
                Peer { fail: false }.advertisements().await
            }
            async fn run(&self, _node: &NodeAdvertisement, _job: &FactoryJob) -> Result<RunResult> {
                self.0.notify_one();
                std::future::pending().await
            }
        }
        let db = Arc::new(store());
        let started = Arc::new(tokio::sync::Notify::new());
        let (stop, shutdown) = tokio::sync::watch::channel(false);
        let db_for_loop = Arc::clone(&db);
        let peer = SlowPeer(Arc::clone(&started));
        let host = tokio::spawn(async move {
            dispatch_loop(
                &db_for_loop,
                &peer,
                10,
                std::time::Duration::from_millis(10),
                shutdown,
            )
            .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(2), started.notified())
            .await
            .unwrap();
        stop.send(true).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), host)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            db.lock()
                .unwrap()
                .factory_job("job")
                .unwrap()
                .unwrap()
                .state,
            "running"
        );
        assert_eq!(
            dispatch_one(&db, &Peer { fail: false }, 10).await.unwrap(),
            DispatchOutcome::Idle
        );
    }

    #[tokio::test]
    async fn unavailable_worker_does_not_starve_later_queued_work() {
        use std::sync::Arc;
        struct StalePeer(Arc<Mutex<Vec<String>>>);
        #[async_trait]
        impl Transport for StalePeer {
            async fn advertisements(&self) -> Result<Vec<NodeAdvertisement>> {
                Peer { fail: false }.advertisements().await
            }
            async fn run(&self, _node: &NodeAdvertisement, job: &FactoryJob) -> Result<RunResult> {
                self.0.lock().unwrap().push(job.id.clone());
                Ok(RunResult {
                    outcome: if job.id == "job" {
                        RunOutcome::Unavailable
                    } else {
                        RunOutcome::Done
                    },
                    summary: "fixture".into(),
                })
            }
        }
        let db = Arc::new(store());
        {
            let mut store = db.lock().unwrap();
            let room = RoomKey::new("room");
            let message = store
                .append_message(
                    &room,
                    "alice",
                    RoomParticipantKind::Human,
                    RoomMessageKind::Message,
                    "second",
                    Utc::now(),
                )
                .unwrap();
            store
                .create_factory_job(&NewFactoryJob {
                    id: "later".into(),
                    room_id: "room".into(),
                    message_seq: message.seq as i64,
                    repo: "org/repo".into(),
                    harness: "ocean".into(),
                })
                .unwrap();
        }
        let runs = Arc::new(Mutex::new(Vec::new()));
        let peer = StalePeer(Arc::clone(&runs));
        let (stop, shutdown) = tokio::sync::watch::channel(false);
        let loop_db = Arc::clone(&db);
        let host = tokio::spawn(async move {
            dispatch_loop(
                &loop_db,
                &peer,
                10,
                std::time::Duration::from_millis(10),
                shutdown,
            )
            .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if db
                    .lock()
                    .unwrap()
                    .factory_job("later")
                    .unwrap()
                    .unwrap()
                    .state
                    == "done"
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        stop.send(true).unwrap();
        host.await.unwrap().unwrap();
        assert_eq!(&runs.lock().unwrap()[..2], &["job", "later"]);
        assert_eq!(
            db.lock()
                .unwrap()
                .factory_job("job")
                .unwrap()
                .unwrap()
                .state,
            "queued"
        );
    }

    #[tokio::test]
    async fn unavailable_cooldown_expires_without_restarting() {
        use std::sync::Arc;
        struct UnavailablePeer(
            Arc<Mutex<Vec<std::time::Instant>>>,
            Arc<tokio::sync::Notify>,
        );
        #[async_trait]
        impl Transport for UnavailablePeer {
            async fn advertisements(&self) -> Result<Vec<NodeAdvertisement>> {
                Peer { fail: false }.advertisements().await
            }
            async fn run(&self, _node: &NodeAdvertisement, _job: &FactoryJob) -> Result<RunResult> {
                let mut attempts = self.0.lock().unwrap();
                attempts.push(std::time::Instant::now());
                if attempts.len() == 2 {
                    self.1.notify_one();
                }
                Ok(RunResult {
                    outcome: RunOutcome::Unavailable,
                    summary: "offline".into(),
                })
            }
        }
        let db = Arc::new(store());
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let retried = Arc::new(tokio::sync::Notify::new());
        let peer = UnavailablePeer(Arc::clone(&attempts), Arc::clone(&retried));
        let (stop, shutdown) = tokio::sync::watch::channel(false);
        let host = tokio::spawn(async move {
            dispatch_loop(
                &db,
                &peer,
                10,
                std::time::Duration::from_millis(10),
                shutdown,
            )
            .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(15), retried.notified())
            .await
            .unwrap();
        let times = attempts.lock().unwrap();
        assert!(times[1].duration_since(times[0]) >= std::time::Duration::from_secs(5));
        drop(times);
        stop.send(true).unwrap();
        host.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn oversized_result_holds_its_claim_without_stopping_other_work() {
        use std::sync::Arc;
        struct OversizedPeer;
        #[async_trait]
        impl Transport for OversizedPeer {
            async fn advertisements(&self) -> Result<Vec<NodeAdvertisement>> {
                Peer { fail: false }.advertisements().await
            }
            async fn run(&self, _node: &NodeAdvertisement, job: &FactoryJob) -> Result<RunResult> {
                Ok(RunResult {
                    outcome: RunOutcome::Done,
                    summary: if job.id == "job" {
                        "x".repeat(ocean_store::MAX_FACTORY_RESULT_BYTES + 1)
                    } else {
                        "finished".into()
                    },
                })
            }
        }
        let db = Arc::new(store());
        {
            let mut store = db.lock().unwrap();
            let room = RoomKey::new("room");
            let message = store
                .append_message(
                    &room,
                    "alice",
                    RoomParticipantKind::Human,
                    RoomMessageKind::Message,
                    "second",
                    Utc::now(),
                )
                .unwrap();
            store
                .create_factory_job(&NewFactoryJob {
                    id: "later".into(),
                    room_id: "room".into(),
                    message_seq: message.seq as i64,
                    repo: "org/repo".into(),
                    harness: "ocean".into(),
                })
                .unwrap();
        }
        let (stop, shutdown) = tokio::sync::watch::channel(false);
        let loop_db = Arc::clone(&db);
        let host = tokio::spawn(async move {
            dispatch_loop(
                &loop_db,
                &OversizedPeer,
                10,
                std::time::Duration::from_millis(10),
                shutdown,
            )
            .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if db
                    .lock()
                    .unwrap()
                    .factory_job("later")
                    .unwrap()
                    .unwrap()
                    .state
                    == "done"
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        stop.send(true).unwrap();
        host.await.unwrap().unwrap();
        let store = db.lock().unwrap();
        let held = store.factory_job("job").unwrap().unwrap();
        assert_eq!(held.state, "running");
        assert_eq!(held.result, None);
        let attempts = store.factory_attempts("job").unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].state, "running");
    }
}
