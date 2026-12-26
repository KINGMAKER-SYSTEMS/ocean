//! The work of a change. The registry writer commits it, then the supervisor
//! brings the package's services to the committed revision.
//!
//! - A change runs in a tracked task that its handler only waits for. A client
//!   that hangs up cannot end it between the commit and the supervisor, and
//!   shutdown waits for it.
//! - The writer is blocking file work, so it only runs on the blocking pool.
//! - A finished commit is never answered as an error. HTTP 200 means that the
//!   supervisor runs what the commit asks for, 202 that it still has something to
//!   start or stop. Only the status route shows whether a started service became
//!   healthy.

use std::{collections::HashSet, future::Future, sync::Arc};

use axum::{
    extract::{rejection::PathRejection, Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use ocean_extension::validate_extension_id;
use ocean_spawn::folder::look_in_time;
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::json;
use tokio_util::task::TaskTracker;
use uuid::Uuid;

use super::{authorize, Refusal};
use crate::{
    extension_registry::transaction::{
        ActivitySnapshot, EnablementScope, MutationError, MutationOutcome, RegistryWriter,
        ServiceActivity, TrustRequest, TrustResult,
    },
    extension_service::{ActivationReset, ExtensionSupervisor, SupervisorReconcile},
    room_resources::FOLDER_DOES_NOT_ANSWER,
    AppState,
};

/// Far above a trust request with every binding that a package may ask for.
const MAX_BODY_BYTES: usize = 1024 * 1024;

type ExtensionPath = Result<Path<String>, PathRejection>;

/// What install and update ask for.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceRequest {
    expected_state_revision: u64,
    source: Source,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum Source {
    LocalPath {
        path: String,
    },
    #[expect(dead_code, reason = "a well-formed Git source is refused unread")]
    Git {
        url: String,
        revision: String,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopeRequest {
    expected_state_revision: u64,
    scope: Scope,
}

/// `purge_state` has no default: whoever removes a package says what happens to
/// its data.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveRequest {
    expected_state_revision: u64,
    purge_state: bool,
}

/// `Global` has braces because serde lets a unit variant have unknown fields.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Scope {
    Global {},
    Project { project_id: Uuid },
}

impl From<Scope> for EnablementScope {
    fn from(scope: Scope) -> Self {
        match scope {
            Scope::Global {} => Self::Global,
            Scope::Project { project_id } => Self::Project(project_id),
        }
    }
}

/// Without a supervisor nothing can prove that a package is stopped.
impl ServiceActivity for Option<Arc<ExtensionSupervisor>> {
    fn snapshot(&self, package_id: &str) -> ActivitySnapshot {
        self.as_ref().map_or(
            ActivitySnapshot {
                stopped: false,
                reconciling: false,
            },
            |supervisor| supervisor.snapshot(package_id),
        )
    }
}

impl From<MutationError> for Refusal {
    fn from(error: MutationError) -> Self {
        Self {
            operation_id: Some(error.operation_id),
            committed: error.committed,
            state_revision: error.state_revision,
            code: error.code,
        }
    }
}

/// Its task died, maybe after the commit.
fn unknown() -> Refusal {
    Refusal {
        operation_id: None,
        committed: None,
        state_revision: None,
        code: "registry_outcome_unknown",
    }
}

/// Copies a local folder and records it. It grants nothing and runs nothing.
pub(crate) async fn install(
    State(state): State<AppState>,
    request: Request,
) -> Result<Response, Refusal> {
    authorize(&state, &request)?;
    let request = read_body(request).await?;
    from_source(state, None, request).await
}

/// Replaces a package that is off everywhere. The new version is untrusted, and
/// the old one stays as it was if anything fails before the commit.
pub(crate) async fn update(
    State(state): State<AppState>,
    path: ExtensionPath,
    request: Request,
) -> Result<Response, Refusal> {
    authorize(&state, &request)?;
    let id = extension_id(path)?;
    let request = read_body(request).await?;
    from_source(state, Some(id), request).await
}

/// Copies the source, then installs it, or updates the package `replaced`.
async fn from_source(
    state: AppState,
    replaced: Option<String>,
    request: SourceRequest,
) -> Result<Response, Refusal> {
    let SourceRequest {
        expected_state_revision,
        source,
    } = request;
    let Source::LocalPath { path } = source else {
        return Err(Refusal::before("git_connection_pinning_unavailable"));
    };
    // Few can be copied at once, and one that never ends keeps its place.
    if look_in_time(path.as_ref()).await.is_err() {
        return Err(Refusal::before(FOLDER_DOES_NOT_ANSWER));
    }
    let changes = state.extension_changes.clone();
    tracked(&changes, async move {
        let package = on_writer(&state, move |writer| writer.acquire_local(&path)).await?;
        let id = replaced.clone().unwrap_or_else(|| package.id().to_owned());
        let reset = replaced.is_some().then_some(ActivationReset::Reconfigured);
        let supervisor = state.extension_supervisor.clone();
        let outcome = write(&state, &id, reset, move |writer| match replaced {
            Some(id) => writer.update(&id, expected_state_revision, package, &supervisor),
            None => writer.install(expected_state_revision, package),
        })
        .await?;
        Ok(committed(&state, outcome, reset).await)
    })
    .await
}

/// Without `confirm_grant_diff` this only shows what would change. With it,
/// services start, restart or stop in scopes that are already enabled.
pub(crate) async fn trust(
    State(state): State<AppState>,
    path: ExtensionPath,
    request: Request,
) -> Result<Response, Refusal> {
    authorize(&state, &request)?;
    let id = extension_id(path)?;
    let request: TrustRequest = read_body(request).await?;
    let changes = state.extension_changes.clone();
    tracked(&changes, async move {
        let reset = Some(ActivationReset::Reconfigured);
        let digest = request.digest.clone();
        let target = id.clone();
        let trusted = write(&state, &id, reset, move |writer| {
            writer.trust(&target, request)
        })
        .await?;
        Ok(match trusted {
            TrustResult::Applied(outcome) => committed(&state, outcome, reset).await,
            TrustResult::Preview {
                state_revision,
                preview,
            } => Json(json!({
                "ok": true,
                "applied": false,
                "committed": false,
                "state_revision": state_revision,
                "id": id,
                "digest": digest,
                "preview": preview,
            }))
            .into_response(),
        })
    })
    .await
}

pub(crate) async fn enable(
    state: State<AppState>,
    path: ExtensionPath,
    request: Request,
) -> Result<Response, Refusal> {
    change_scope(state, path, request, RegistryWriter::enable, None).await
}

pub(crate) async fn disable(
    state: State<AppState>,
    path: ExtensionPath,
    request: Request,
) -> Result<Response, Refusal> {
    let reset = Some(ActivationReset::Disabled);
    change_scope(state, path, request, RegistryWriter::disable, reset).await
}

type ScopeChange = fn(
    &RegistryWriter,
    &str,
    u64,
    EnablementScope,
    &HashSet<Uuid>,
) -> Result<MutationOutcome, MutationError>;

async fn change_scope(
    State(state): State<AppState>,
    path: ExtensionPath,
    request: Request,
    change: ScopeChange,
    reset: Option<ActivationReset>,
) -> Result<Response, Refusal> {
    authorize(&state, &request)?;
    let id = extension_id(path)?;
    let ScopeRequest {
        expected_state_revision,
        scope,
    } = read_body(request).await?;
    let changes = state.extension_changes.clone();
    tracked(&changes, async move {
        let runtime = Arc::clone(&state.runtime);
        let target = id.clone();
        let outcome = write(&state, &id, reset, move |writer| {
            // An unreadable list must not block the global off switch.
            let projects = match scope {
                Scope::Global {} => HashSet::new(),
                Scope::Project { .. } => runtime
                    .list_projects()
                    .map_err(|_| Refusal::before("project_registry_unavailable"))?
                    .into_iter()
                    .map(|project| project.id)
                    .collect(),
            };
            change(
                writer,
                &target,
                expected_state_revision,
                scope.into(),
                &projects,
            )
            .map_err(Refusal::from)
        })
        .await?;
        let reset = reset.map(|reset| {
            if outcome.effective {
                ActivationReset::Narrowed
            } else {
                reset
            }
        });
        Ok(committed(&state, outcome, reset).await)
    })
    .await
}

/// Takes a package that is off everywhere out of the registry and deletes its
/// files, its data only with `purge_state`.
pub(crate) async fn remove(
    State(state): State<AppState>,
    path: ExtensionPath,
    request: Request,
) -> Result<Response, Refusal> {
    authorize(&state, &request)?;
    let id = extension_id(path)?;
    let RemoveRequest {
        expected_state_revision,
        purge_state,
    } = read_body(request).await?;
    let changes = state.extension_changes.clone();
    tracked(&changes, async move {
        let reset = Some(ActivationReset::Disabled);
        let supervisor = state.extension_supervisor.clone();
        let target = id.clone();
        let outcome = write(&state, &id, reset, move |writer| {
            writer.remove(&target, expected_state_revision, purge_state, &supervisor)
        })
        .await?;
        Ok(committed(&state, outcome, reset).await)
    })
    .await
}

fn extension_id(path: ExtensionPath) -> Result<String, Refusal> {
    path.ok()
        .map(|Path(id)| id)
        .filter(|id| validate_extension_id(id).is_ok())
        .ok_or_else(|| Refusal::before("invalid_extension_id"))
}

async fn read_body<T: DeserializeOwned>(request: Request) -> Result<T, Refusal> {
    let body = axum::body::to_bytes(request.into_body(), MAX_BODY_BYTES)
        .await
        .ok();
    body.and_then(|body| serde_json::from_slice(&body).ok())
        .ok_or_else(|| Refusal::before("invalid_request"))
}

pub(super) async fn tracked(
    changes: &TaskTracker,
    change: impl Future<Output = Result<Response, Refusal>> + Send + 'static,
) -> Result<Response, Refusal> {
    changes
        .spawn(change)
        .await
        .unwrap_or_else(|_| Err(unknown()))
}

async fn on_writer<T: Send + 'static, E: Into<Refusal>>(
    state: &AppState,
    work: impl FnOnce(&RegistryWriter) -> Result<T, E> + Send + 'static,
) -> Result<T, Refusal> {
    let config_dir = state.runtime.config_dir().to_path_buf();
    let shutdown = state.shutdown.clone();
    tokio::task::spawn_blocking(move || {
        let writer = RegistryWriter::new(config_dir).with_shutdown(shutdown);
        work(&writer).map_err(Into::into)
    })
    .await
    .unwrap_or_else(|_| Err(unknown()))
}

/// One change under the registry lock. A refused one can still have moved the
/// registry: the writer first finishes what an earlier change left behind, and
/// a change that failed may have committed. The supervisor follows that before
/// the refusal goes out, and the refusal does not mention it.
pub(super) async fn write<T: Send + 'static, E: Into<Refusal>>(
    state: &AppState,
    id: &str,
    reset: Option<ActivationReset>,
    change: impl FnOnce(&RegistryWriter) -> Result<T, E> + Send + 'static,
) -> Result<T, Refusal> {
    let refusal = match on_writer(state, change).await {
        Ok(done) => return Ok(done),
        Err(refusal) => refusal,
    };
    let supervisor = match &state.extension_supervisor {
        Some(supervisor) if !state.shutdown.is_cancelled() => supervisor,
        _ => return Err(refusal),
    };
    match refusal.state_revision {
        // It may have committed, so it may have ended the activation. Without a
        // proven revision, any that the pass reads will do.
        revision if refusal.committed != Some(false) => {
            supervisor
                .reconcile_registry(revision.unwrap_or(0), id, reset)
                .await;
        }
        Some(revision) if supervisor.reconciled_revision() != Some(revision) => {
            supervisor.reconcile_registry(revision, id, None).await;
        }
        _ => {}
    }
    Err(refusal)
}

/// Has the supervisor follow a commit, and answers for both.
async fn committed(
    state: &AppState,
    outcome: MutationOutcome,
    reset: Option<ActivationReset>,
) -> Response {
    let followed = match &state.extension_supervisor {
        // The next start brings it in.
        Some(supervisor) if state.shutdown.is_cancelled() => SupervisorReconcile::Pending {
            owned: !supervisor.snapshot(&outcome.id).stopped,
        },
        Some(supervisor) => {
            supervisor
                .reconcile_registry(outcome.state_revision, &outcome.id, reset)
                .await
        }
        None => SupervisorReconcile::Blocked { owned: false },
    };
    let (status, reconciliation, reap) =
        progress(followed, reset.is_some(), outcome.retention_cleanup_pending);
    (
        status,
        Json(json!({
            "ok": true,
            "mutation": {
                "operation_id": outcome.operation_id,
                "committed": outcome.committed,
                "state_revision": outcome.state_revision,
                "id": outcome.id,
                "digest": outcome.digest,
                "effective": outcome.effective,
                "reconciliation": reconciliation,
                "reap": reap,
            }
        })),
    )
        .into_response()
}

/// The status, `reconciliation` and `reap` of a commit. `ended` says that the
/// change ended the package's activation, so a process it still has must go.
/// `files_left` says that a removal could not delete every file; the writer
/// tries again before the next change and at the next start.
pub(super) fn progress(
    followed: SupervisorReconcile,
    ended: bool,
    files_left: bool,
) -> (StatusCode, &'static str, &'static str) {
    let left = |owned: bool| {
        if owned && ended {
            "pending"
        } else {
            "not_required"
        }
    };
    let (status, reconciliation, reap) = match followed {
        SupervisorReconcile::Complete { reaped: true } => (StatusCode::OK, "complete", "complete"),
        SupervisorReconcile::Complete { reaped: false } => {
            (StatusCode::OK, "complete", "not_required")
        }
        SupervisorReconcile::CleanupIncomplete => (StatusCode::ACCEPTED, "pending", "pending"),
        SupervisorReconcile::Pending { owned } => (StatusCode::ACCEPTED, "pending", left(owned)),
        SupervisorReconcile::Blocked { owned } => (StatusCode::ACCEPTED, "blocked", left(owned)),
    };
    if files_left {
        (StatusCode::ACCEPTED, reconciliation, "pending")
    } else {
        (status, reconciliation, reap)
    }
}
