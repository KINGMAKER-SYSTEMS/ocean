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
    let Some(job) = jobs.into_iter().next() else {
        return Ok(DispatchOutcome::Idle);
    };
    let nodes = transport.advertisements().await?;
    let Some(node) = select_node(&nodes, &job.harness, minimum_free_gb) else {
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
}
