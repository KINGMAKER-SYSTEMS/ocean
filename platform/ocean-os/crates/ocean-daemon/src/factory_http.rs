//! Factory routes hosted by the daemon.
//!
//! Once any tailnet node is enrolled, room routes require that node's key.
//! An empty enrollment keeps the existing loopback trust so a single-node
//! Ocean still answers.

use axum::{
    extract::{rejection::JsonRejection, Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use ocean_factory::{
    admit_node, cursor_local_cwd, intake, merge_allowed, place, reject_banned_flags, AdmitError,
    CheckReport, EnrolledNode, HarnessKind, MIN_FREE_GB,
};
use ocean_store::{FactoryJobRow, TailnetNodeRow};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    persistent_rooms::with_rooms,
    room_agent_authority::{operator, ApiError},
    AppState,
};

const TAILNET_HEADER: &str = "x-ocean-tailnet-node";

fn require_tailnet(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<EnrolledNode>, (StatusCode, Json<Value>)> {
    let presented = headers
        .get(TAILNET_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let decision = with_rooms(state, |store| match store.tailnet_nodes() {
        Ok(rows) => admit_node(&enrolled_from(&rows), presented.as_deref())
            .map_err(StoreAdmit::Admit),
        Err(error) => Err(StoreAdmit::Store(error)),
    });
    match decision {
        Ok(node) => Ok(node),
        Err(StoreAdmit::Admit(AdmitError::Required)) => Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({"ok": false, "error": "tailnet_required"})),
        )),
        Err(StoreAdmit::Admit(AdmitError::UnknownNode)) => Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({"ok": false, "error": "tailnet_node_unknown"})),
        )),
        Err(StoreAdmit::Store(_)) => Err(ApiError::internal("tailnet_store").response()),
    }
}

fn enrolled_from(rows: &[TailnetNodeRow]) -> Vec<EnrolledNode> {
    rows.iter()
        .map(|row| EnrolledNode {
            node_key: row.node_key.clone(),
            member_id: row.member_id.clone(),
            free_gb: row.free_gb,
            slots: row.slots,
            doctor_ok: row.doctor_ok,
            harnesses: row
                .harnesses
                .split(',')
                .filter_map(HarnessKind::parse)
                .collect(),
        })
        .collect()
}

#[derive(Deserialize)]
pub(super) struct EnrollBody {
    node_key: String,
    member_id: String,
    user_login: String,
    free_gb: u32,
    slots: u32,
    doctor_ok: bool,
    harnesses: Vec<String>,
}

pub(super) async fn tailnet_list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    if let Err(error) = require_tailnet(&state, &headers) {
        return error;
    }
    match with_rooms(&state, |store| store.tailnet_nodes()) {
        Ok(nodes) => (
            StatusCode::OK,
            Json(json!({"ok": true, "nodes": nodes.iter().map(node_json).collect::<Vec<_>>()})),
        ),
        Err(_) => ApiError::internal("tailnet_store").response(),
    }
}

pub(super) async fn tailnet_enroll(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<EnrollBody>, JsonRejection>,
) -> (StatusCode, Json<Value>) {
    if let Err(error) = operator(&state, &headers) {
        return error.response();
    }
    let Ok(Json(body)) = body else {
        return ApiError::bad_request("invalid_request").response();
    };
    if !ocean_factory::node_key_ok(&body.node_key) || !ocean_factory::member_id_ok(&body.member_id)
    {
        return ApiError::bad_request("invalid_tailnet_node").response();
    }
    if body.harnesses.iter().any(|kind| HarnessKind::parse(kind).is_none()) {
        return ApiError::bad_request("invalid_harness").response();
    }
    let row = TailnetNodeRow {
        node_key: body.node_key,
        member_id: body.member_id,
        user_login: body.user_login,
        free_gb: body.free_gb,
        slots: body.slots,
        doctor_ok: body.doctor_ok,
        harnesses: body.harnesses.join(","),
    };
    match with_rooms(&state, |store| store.upsert_tailnet_node(&row)) {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({"ok": true, "node": node_json(&row)})),
        ),
        Err(_) => ApiError::bad_request("invalid_tailnet_node").response(),
    }
}

fn node_json(row: &TailnetNodeRow) -> Value {
    json!({
        "node_key": row.node_key,
        "member_id": row.member_id,
        "user_login": row.user_login,
        "free_gb": row.free_gb,
        "slots": row.slots,
        "doctor_ok": row.doctor_ok,
        "harnesses": row.harnesses,
    })
}

#[derive(Deserialize)]
pub(super) struct WorkBody {
    prompt: String,
    harness: String,
    #[serde(default)]
    extra_args: Vec<String>,
    #[serde(default)]
    cursor_cwd: Option<String>,
}

pub(super) async fn work_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(key): Path<String>,
) -> (StatusCode, Json<Value>) {
    if let Err(error) = require_tailnet(&state, &headers) {
        return error;
    }
    match with_rooms(&state, |store| store.factory_jobs(&key)) {
        Ok(jobs) => (
            StatusCode::OK,
            Json(json!({"ok": true, "jobs": jobs.iter().map(job_json).collect::<Vec<_>>()})),
        ),
        Err(_) => ApiError::internal("factory_store").response(),
    }
}

pub(super) async fn work_submit(
    State(state): State<AppState>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Result<Json<WorkBody>, JsonRejection>,
) -> (StatusCode, Json<Value>) {
    let Ok(Json(body)) = body else {
        return ApiError::bad_request("invalid_request").response();
    };
    let caller = match require_tailnet(&state, &headers) {
        Ok(caller) => caller,
        Err(error) => return error,
    };
    let Some(harness) = HarnessKind::parse(&body.harness) else {
        return ApiError::bad_request("invalid_harness").response();
    };
    if reject_banned_flags(&body.extra_args).is_err() {
        return ApiError::bad_request("harness_sandbox_bypass").response();
    }
    if harness == HarnessKind::Cursor {
        if let Some(cwd) = body.cursor_cwd.as_deref() {
            if cursor_local_cwd(cwd).is_err() {
                return ApiError::bad_request("invalid_cursor_cwd").response();
            }
        }
    }
    let created = with_rooms(&state, |store| {
        let nodes = enrolled_from(&store.tailnet_nodes()?);
        let author = caller
            .as_ref()
            .map(|node| node.member_id.clone())
            .unwrap_or_else(|| "local".to_string());
        let prompt = intake(true, &body.prompt).map_err(|_| AdmitError::Required)?;
        let node_key = place(&nodes, harness);
        let state_name = if node_key.is_some() {
            "assigned"
        } else {
            "stuck"
        };
        let job = FactoryJobRow {
            id: uuid::Uuid::new_v4().to_string(),
            room_id: key.clone(),
            author_member_id: author,
            prompt,
            harness: harness.as_str().to_string(),
            state: state_name.to_string(),
            node_key,
            head_sha: None,
        };
        store.insert_factory_job(&job)?;
        Ok::<_, StoreAdmit>(job)
    });
    match created {
        Ok(job) => (StatusCode::CREATED, Json(json!({"ok": true, "job": job_json(&job)}))),
        Err(StoreAdmit::Admit(AdmitError::Required)) => {
            ApiError::bad_request("empty_work").response()
        }
        Err(StoreAdmit::Admit(AdmitError::UnknownNode)) => (
            StatusCode::UNAUTHORIZED,
            Json(json!({"ok": false, "error": "tailnet_node_unknown"})),
        ),
        Err(StoreAdmit::Store(error)) => {
            let _ = error;
            ApiError::internal("factory_store").response()
        }
    }
}

enum StoreAdmit {
    Admit(AdmitError),
    Store(ocean_store::RoomStoreError),
}

impl From<AdmitError> for StoreAdmit {
    fn from(error: AdmitError) -> Self {
        Self::Admit(error)
    }
}

impl From<ocean_store::RoomStoreError> for StoreAdmit {
    fn from(error: ocean_store::RoomStoreError) -> Self {
        Self::Store(error)
    }
}

#[derive(Deserialize)]
pub(super) struct FinishBody {
    head: String,
    checks: Vec<FinishCheck>,
}

#[derive(Deserialize)]
pub(super) struct FinishCheck {
    name: String,
    passed: bool,
    required: bool,
}

pub(super) async fn work_finish(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((key, job_id)): Path<(String, String)>,
    body: Result<Json<FinishBody>, JsonRejection>,
) -> (StatusCode, Json<Value>) {
    if let Err(error) = require_tailnet(&state, &headers) {
        return error;
    }
    let Ok(Json(body)) = body else {
        return ApiError::bad_request("invalid_request").response();
    };
    let finished = with_rooms(&state, |store| {
        let Some(job) = store.factory_job(&key, &job_id)? else {
            return Ok(None);
        };
        let observed = job.head_sha.clone().unwrap_or_else(|| body.head.clone());
        let checks: Vec<CheckReport> = body
            .checks
            .iter()
            .map(|check| CheckReport {
                name: check.name.clone(),
                passed: check.passed,
                required: check.required,
            })
            .collect();
        let merged = merge_allowed(&observed, &body.head, &checks);
        let state_name = if merged { "merged" } else { "ci_wait" };
        store.set_factory_job_outcome(&key, &job_id, state_name, &body.head)?;
        store.factory_job(&key, &job_id)
    });
    match finished {
        Ok(Some(job)) => (StatusCode::OK, Json(json!({"ok": true, "job": job_json(&job)}))),
        Ok(None) => ApiError::not_found("unknown_factory_job").response(),
        Err(_) => ApiError::internal("factory_store").response(),
    }
}

fn job_json(job: &FactoryJobRow) -> Value {
    json!({
        "id": job.id,
        "room_id": job.room_id,
        "author_member_id": job.author_member_id,
        "prompt": job.prompt,
        "harness": job.harness,
        "state": job.state,
        "node_key": job.node_key,
        "head_sha": job.head_sha,
        "min_free_gb": MIN_FREE_GB,
    })
}
