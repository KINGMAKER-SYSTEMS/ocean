use crate::placement::{select_node, NodeAdvertisement};
use anyhow::{anyhow, Result};
use async_trait::async_trait;
use ocean_store::{FactoryJob, SqliteRoomStore};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;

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
    let jobs = store
        .lock()
        .map_err(|_| anyhow!("factory store poisoned"))?
        .queued_factory_jobs()?;
    if jobs.is_empty() {
        return Ok(DispatchOutcome::Idle);
    }
    let nodes = transport.advertisements().await?;
    // An unavailable harness must not block later jobs for which there is
    // capacity. Preserve FIFO order among jobs that can actually be placed.
    let Some((job, node)) = jobs
        .into_iter()
        .find_map(|job| select_node(&nodes, &job.harness, minimum_free_gb).map(|node| (job, node)))
    else {
        return Ok(DispatchOutcome::NoCapacity);
    };
    if !store
        .lock()
        .map_err(|_| anyhow!("factory store poisoned"))?
        .claim_factory_job(&job.id, &node.node_id)?
    {
        return Ok(DispatchOutcome::Contended);
    }
    let claimed = store
        .lock()
        .map_err(|_| anyhow!("factory store poisoned"))?
        .factory_job(&job.id)?
        .ok_or_else(|| anyhow!("claimed job missing"))?;
    let result = match transport.run(node, &claimed).await {
        Ok(result) => result,
        Err(_) => return Ok(DispatchOutcome::Uncertain(job.id)),
    };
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
    Ok(DispatchOutcome::Settled(job.id))
}

/// Serial host loop. The caller owns exactly one loop for a store and must
/// supply an authenticated transport and a confined worker implementation.
/// Cancelling while a run is in flight leaves its durable claim untouched:
/// the remote may have started, so a restart must not replay that work.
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
    loop {
        tokio::select! {
            biased;
            _ = shutdown.wait_for(|stopping| *stopping) => return Ok(()),
            _ = ticks.tick() => {}
        }
        tokio::select! {
            biased;
            _ = shutdown.wait_for(|stopping| *stopping) => return Ok(()),
            result = dispatch_one(store, transport, minimum_free_gb) => { result?; }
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
}
