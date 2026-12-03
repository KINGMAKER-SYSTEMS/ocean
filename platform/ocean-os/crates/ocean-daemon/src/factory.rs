//! The daemon's policy-bound entrance to the durable factory queue.
//!
//! Submission only records work. Dispatch is deliberately not started until
//! authenticated worker transport and worker isolation are available.
use crate::{
    persistent_rooms::{publish_room_wake, with_rooms},
    tailnet::PeerIdentity,
    AppState,
};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Extension, Json,
};
use ocean_core::RoomKey;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path as FsPath;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    rules: Vec<Rule>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    room: String,
    repo: String,
    harness: String,
}

fn admitted(config: &FsPath, room: &str, repo: &str, harness: &str) -> bool {
    // Never accept policy from the submitter or fall back to an open default.
    let Ok(text) = std::fs::read_to_string(config.join("factory.toml")) else {
        return false;
    };
    let Ok(policy) = toml::from_str::<Policy>(&text) else {
        return false;
    };
    policy
        .rules
        .iter()
        .any(|rule| rule.room == room && rule.repo == repo && rule.harness == harness)
}
fn id_ok(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}
fn repo_ok(value: &str) -> bool {
    let mut parts = value.split('/');
    let valid = |s: &str| {
        !s.is_empty()
            && !s.starts_with('.')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    matches!((parts.next(), parts.next(), parts.next()), (Some(owner), Some(name), None) if valid(owner) && valid(name))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Submission {
    event_id: String,
    job_id: String,
    body: String,
    repo: String,
    harness: String,
    expected_member: String,
    expected_user_id: u64,
}
pub(crate) async fn submit(
    State(state): State<AppState>,
    Extension(peer): Extension<PeerIdentity>,
    Path(key): Path<String>,
    Json(req): Json<Submission>,
) -> (StatusCode, Json<Value>) {
    if req.expected_member != peer.member_id || req.expected_user_id != peer.user_id {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"ok":false,"error":"replicated_member_changed"})),
        );
    }
    let item = ocean_store::ReplicationWorkPending {
        event_id: req.event_id.clone(),
        source_node: peer.node_key.clone(),
        author_id: peer.member_id.clone(),
        user_id: peer.user_id,
        body: req.body.clone(),
        job_id: req.job_id.clone(),
        repo: req.repo.clone(),
        harness: req.harness.clone(),
    };
    if !id_ok(&req.event_id)
        || !id_ok(&req.job_id)
        || !repo_ok(&req.repo)
        || !matches!(
            req.harness.as_str(),
            "ocean" | "claude-cli" | "codex-cli" | "cursor"
        )
        || !admitted(state.runtime.config_dir(), &key, &req.repo, &req.harness)
    {
        let room = RoomKey::new(&key);
        match with_rooms(&state, |store| store.reject_ordering_work(&room, &item)) {
            Ok(ocean_store::OrderingRejection::Rejected) => {
                return (
                    StatusCode::OK,
                    Json(
                        json!({"ok":false,"rejection":ocean_store::ReplicationRejection { item, reason: "policy_denied".into() }}),
                    ),
                )
            }
            Ok(ocean_store::OrderingRejection::AlreadyAccepted) => {}
            Err(_) => {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({"ok":false,"error":"factory_submission_unresolved"})),
                )
            }
        }
    }
    let room = RoomKey::new(key);
    let result = with_rooms(&state, |store| {
        store.submit_factory_message(
            &room,
            &peer.node_key,
            &peer.member_id,
            peer.user_id,
            &req.event_id,
            &req.body,
            &req.job_id,
            &req.repo,
            &req.harness,
            chrono::Utc::now(),
        )
    });
    match result {
        Ok((message, job)) => {
            publish_room_wake(&state, &room, &message);
            (
                StatusCode::OK,
                Json(json!({"ok":true,"message":message,"job":job})),
            )
        }
        Err(_) => (
            StatusCode::CONFLICT,
            Json(json!({"ok":false,"error":"factory_submission_rejected"})),
        ),
    }
}

/// Remote work uses only the live connection's enrolled certificate and a
/// store-transactional policy. A file policy can serve legacy local clients,
/// but cannot authorize or reject a remote submission.
pub(crate) async fn submit_authenticated(
    State(state): State<AppState>,
    Extension(peer): Extension<PeerIdentity>,
    enrollment: Option<Extension<ocean_store::AuthorityEnrollment>>,
    axum::extract::ConnectInfo(remote): axum::extract::ConnectInfo<std::net::SocketAddr>,
    Path(key): Path<String>,
    Json(req): Json<Submission>,
) -> (StatusCode, Json<Value>) {
    let Some(Extension(enrollment)) = enrollment else {
        if !remote.ip().is_loopback() {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"ok":false,"error":"connection_identity_required"})),
            );
        }
        return submit(State(state), Extension(peer), Path(key), Json(req)).await;
    };
    let Ok(Some(_permit)) = state.room_authority_fence.acquire(enrollment.certificate_sha256, || true).await else {
        return (StatusCode::FORBIDDEN, Json(json!({"ok":false,"error":"connection_authority_unavailable"})));
    };
    if req.expected_member != peer.member_id || req.expected_user_id != peer.user_id {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"ok":false,"error":"replicated_member_changed"})),
        );
    }
    let room = RoomKey::new(key);
    let item = ocean_store::ReplicationWorkPending {
        event_id: req.event_id.clone(),
        source_node: peer.node_key.clone(),
        author_id: peer.member_id.clone(),
        user_id: peer.user_id,
        body: req.body.clone(),
        job_id: req.job_id.clone(),
        repo: req.repo.clone(),
        harness: req.harness.clone(),
    };
    let valid = id_ok(&req.event_id)
        && id_ok(&req.job_id)
        && repo_ok(&req.repo)
        && matches!(
            req.harness.as_str(),
            "ocean" | "claude-cli" | "codex-cli" | "cursor"
        );
    let result = with_rooms(&state, |store| {
        if valid {
            if let Ok((message, job)) = store.submit_factory_message_bound(
                &room,
                &peer.node_key,
                &peer.member_id,
                peer.user_id,
                &req.event_id,
                &req.body,
                &req.job_id,
                &req.repo,
                &req.harness,
                chrono::Utc::now(),
                &enrollment,
            ) {
                return Ok::<_, ocean_store::RoomStoreError>(Some((message, job)));
            }
        }
        match store.reject_ordering_work_bound(&room, &item, &enrollment)? {
            ocean_store::OrderingRejection::Rejected => Ok(None),
            ocean_store::OrderingRejection::AlreadyAccepted => {
                Err(ocean_store::RoomStoreError::Encode(
                    "accepted submission cannot be rejected".into(),
                ))
            }
        }
    });
    match result {
        Ok(Some((message, job))) => {
            publish_room_wake(&state, &room, &message);
            (
                StatusCode::OK,
                Json(json!({"ok":true,"message":message,"job":job})),
            )
        }
        Ok(None) => (
            StatusCode::OK,
            Json(
                json!({"ok":false,"rejection":ocean_store::ReplicationRejection { item, reason: "policy_denied".into() }}),
            ),
        ),
        Err(_) => (
            StatusCode::CONFLICT,
            Json(json!({"ok":false,"error":"factory_submission_unresolved"})),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_core::{RoomParticipant, RoomParticipantKind};
    use ocean_store::RoomStore;
    #[tokio::test]
    async fn bound_work_policy_and_replay_are_checked_transactionally() {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let room = RoomKey::new("shared");
        let now = chrono::Utc::now();
        let enrollment = {
            let mut store = state.rooms.lock().unwrap();
            store.create(room.clone(), "Shared", None, now).unwrap();
            store
                .add_participant(
                    &room,
                    RoomParticipant {
                        id: "alice".into(),
                        kind: RoomParticipantKind::Human,
                        display_name: "Alice".into(),
                    },
                    now,
                )
                .unwrap();
            store
                .configure_room_replication(&room, "nodekey:one", true)
                .unwrap();
            store
                .authority_enroll([1; 32], "nodekey:one", 1, "alice")
                .unwrap()
        };
        let peer = PeerIdentity {
            node_key: "nodekey:one".into(),
            user_id: 1,
            member_id: "alice".into(),
        };
        let body = |event: &str, job: &str| Submission {
            event_id: event.into(),
            job_id: job.into(),
            body: "fix".into(),
            repo: "owner/repo".into(),
            harness: "ocean".into(),
            expected_member: "alice".into(),
            expected_user_id: 1,
        };
        let remote = axum::extract::ConnectInfo("100.90.0.1:1234".parse().unwrap());
        let rejected = submit_authenticated(
            State(state.clone()),
            Extension(peer.clone()),
            Some(Extension(enrollment.clone())),
            remote,
            Path("shared".into()),
            Json(body("denied", "job-denied")),
        )
        .await;
        assert_eq!(rejected.1["rejection"]["reason"], "policy_denied");
        state
            .rooms
            .lock()
            .unwrap()
            .authority_set_factory_rule(&room, "owner/repo", "ocean", true)
            .unwrap();
        let replay = submit_authenticated(
            State(state.clone()),
            Extension(peer.clone()),
            Some(Extension(enrollment.clone())),
            remote,
            Path("shared".into()),
            Json(body("denied", "job-denied")),
        )
        .await;
        assert_eq!(replay.1.0, rejected.1.0);
        let accepted = submit_authenticated(
            State(state.clone()),
            Extension(peer.clone()),
            Some(Extension(enrollment.clone())),
            remote,
            Path("shared".into()),
            Json(body("accepted", "job-accepted")),
        )
        .await;
        assert_eq!(accepted.1["job"]["id"], "job-accepted");
        state
            .rooms
            .lock()
            .unwrap()
            .authority_set_factory_rule(&room, "owner/repo", "ocean", false)
            .unwrap();
        let replay = submit_authenticated(
            State(state.clone()),
            Extension(peer.clone()),
            Some(Extension(enrollment.clone())),
            remote,
            Path("shared".into()),
            Json(body("accepted", "job-accepted")),
        )
        .await;
        assert_eq!(replay.1["job"], accepted.1["job"]);
        state
            .rooms
            .lock()
            .unwrap()
            .authority_revoke(&[1; 32])
            .unwrap();
        let revoked = submit_authenticated(
            State(state),
            Extension(peer),
            Some(Extension(enrollment)),
            remote,
            Path("shared".into()),
            Json(body("accepted", "job-accepted")),
        )
        .await;
        assert_eq!(revoked.0, StatusCode::CONFLICT);
    }
    #[tokio::test]
    async fn intake_requires_exact_operator_policy_and_rechecks_membership() {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let room = RoomKey::new("shared");
        let now = chrono::Utc::now();
        {
            let mut store = state.rooms.lock().unwrap();
            store.create(room.clone(), "Shared", None, now).unwrap();
            store
                .add_participant(
                    &room,
                    RoomParticipant {
                        id: "alice".into(),
                        kind: RoomParticipantKind::Human,
                        display_name: "Alice".into(),
                    },
                    now,
                )
                .unwrap();
            store
                .configure_room_replication(&room, "nodekey:one", true)
                .unwrap();
        }
        let peer = PeerIdentity {
            node_key: "nodekey:one".into(),
            user_id: 1,
            member_id: "alice".into(),
        };
        let body = || Submission {
            event_id: "event-1".into(),
            job_id: "job-1".into(),
            body: "fix it".into(),
            repo: "owner/repo".into(),
            harness: "ocean".into(),
            expected_member: "alice".into(),
            expected_user_id: 1,
        };
        let mut denied = body();
        denied.event_id = "denied-event".into();
        denied.job_id = "denied-job".into();
        let rejected = submit(
            State(state.clone()),
            Extension(peer.clone()),
            Path("shared".into()),
            Json(denied),
        )
        .await;
        assert_eq!(rejected.0, StatusCode::OK);
        assert_eq!(rejected.1["rejection"]["reason"], "policy_denied");
        std::fs::write(
            state.runtime.config_dir().join("factory.toml"),
            "[[rules]]\nroom = 'shared'\nrepo = 'owner/repo'\nharness = 'ocean'\n",
        )
        .unwrap();
        let mut rebound = body();
        rebound.expected_member = "bob".into();
        assert_eq!(
            submit(
                State(state.clone()),
                Extension(peer.clone()),
                Path("shared".into()),
                Json(rebound)
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert!(state
            .rooms
            .lock()
            .unwrap()
            .factory_job("job-1")
            .unwrap()
            .is_none());
        let mut rebound_user = body();
        rebound_user.expected_user_id = 2;
        assert_eq!(
            submit(
                State(state.clone()),
                Extension(peer.clone()),
                Path("shared".into()),
                Json(rebound_user)
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        let first = submit(
            State(state.clone()),
            Extension(peer.clone()),
            Path("shared".into()),
            Json(body()),
        )
        .await;
        assert_eq!(first.0, StatusCode::OK);
        assert_eq!(first.1["job"]["state"], "queued");
        assert_eq!(first.1["job"]["requested_by"], "alice");
        let replay = submit(
            State(state.clone()),
            Extension(peer.clone()),
            Path("shared".into()),
            Json(body()),
        )
        .await;
        assert_eq!(first.1["job"], replay.1["job"]);
        let mut different = body();
        different.repo = "other/repo".into();
        assert_eq!(
            submit(
                State(state.clone()),
                Extension(peer.clone()),
                Path("shared".into()),
                Json(different)
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        state
            .rooms
            .lock()
            .unwrap()
            .remove_participant(&room, "alice", now)
            .unwrap();
        assert_eq!(
            submit(
                State(state),
                Extension(peer),
                Path("shared".into()),
                Json(body())
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
    }
    #[test]
    fn repository_identifiers_and_ids_are_bounded() {
        assert!(repo_ok("owner/repo.git"));
        for value in [
            "../repo",
            "owner/repo/extra",
            "https://github.com/a/b",
            "owner/",
        ] {
            assert!(!repo_ok(value));
        }
        assert!(id_ok("job-123"));
        assert!(!id_ok("../job"));
    }
}
