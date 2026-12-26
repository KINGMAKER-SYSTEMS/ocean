use super::{
    filesystem::{expand_tilde, try_canonicalize},
    AppState,
};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use chrono::Utc;
use ocean_agent::Folder;
use ocean_core::{Project, ProjectConfig, ProjectId, ProjectResponse};
use ocean_spawn::folder::{read_in, start_in};
use serde_json::json;
use std::collections::{HashMap, HashSet};

/// Per-command wall-clock budget for every git subprocess spawned while
/// enriching a project listing. On expiry the child is killed and reaped, so
/// one slow checkout (large repo, cold cache, network filesystem) degrades to
/// absent git fields instead of stalling the route or leaking a git process.
const GIT_ENRICHMENT_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1500);

/// Upper bound on git subprocesses a single `GET /v1/projects` page runs at
/// once. Pages are capped at `ocean_agent::MAX_LIST_LIMIT`, so this bound —
/// not the page size — is the worst-case number of simultaneous git children.
const PROJECT_ENRICHMENT_CONCURRENCY: usize = 4;

/// Publish the committed registered-project snapshot synchronously before a
/// create/delete response returns. Lifecycle publication thereafter performs no
/// project-registry or filesystem I/O.
pub(super) async fn publish_extension_project_snapshot(
    state: &AppState,
) -> Result<(), &'static str> {
    let projects = state.runtime.list_projects().map_err(|_| {
        tracing::warn!(
            reason = "project_snapshot_unavailable",
            "committed extension project snapshot could not be refreshed"
        );
        "extension_project_snapshot_recovery_required"
    })?;
    let project_ids: HashSet<uuid::Uuid> = projects.iter().map(|project| project.id).collect();
    // Change publication-time classification first so a committed delete can
    // never leak new facts through the obsolete scope while process reaping is
    // reconciled. A supervisor failure remains an explicit committed recovery
    // error rather than a false success response.
    state
        .extension_lifecycle
        .update_registered_project_snapshot(
            projects
                .into_iter()
                .map(|project| (project.workspace_root, project.id))
                .collect(),
        );
    if let Some(supervisor) = &state.extension_supervisor {
        supervisor
            .update_project_snapshot(project_ids)
            .await
            .map_err(|_| {
                tracing::warn!(
                    reason = "project_supervisor_reconciliation_failed",
                    "committed extension project snapshot requires recovery"
                );
                "extension_project_reconciliation_recovery_required"
            })?;
    }
    Ok(())
}

#[derive(serde::Deserialize)]
pub(super) struct CreateProjectRequest {
    pub(super) name: String,
    pub(super) workspace_root: String,
    #[serde(default)]
    pub(super) config: ProjectConfig,
}

#[derive(serde::Deserialize)]
pub(super) struct PatchProjectRequest {
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(default)]
    pub(super) config: Option<ProjectConfig>,
}

/// Pagination query for `GET /v1/projects` (OCEAN-250).
#[derive(Debug, serde::Deserialize, Default)]
pub(super) struct ProjectsListQuery {
    /// Max projects to return in this page. Omitted ⇒ the default cap
    /// (`DEFAULT_LIST_LIMIT`); any value is clamped to `MAX_LIST_LIMIT`.
    #[serde(default)]
    pub(super) limit: Option<usize>,
    /// Cursor: the `id` of the last project from the previous page. Omitted ⇒
    /// the first page. Replay `next_cursor` here for the following page.
    #[serde(default)]
    pub(super) cursor: Option<String>,
}

/// Internal Git worktree discovery record. `prunable` is authorization-relevant
/// but deliberately omitted from the public `WorktreeInfo` response shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DiscoveredWorktree {
    pub(super) path: String,
    pub(super) branch: Option<String>,
    pub(super) prunable: bool,
}

/// `GET /v1/projects?limit=&cursor=` — list projects, one bounded page at a time
/// (OCEAN-250): the registered ones newest-first, then the Git repositories of the
/// chats with `implicit: true`, newest-first too. The `projects` array shape is
/// unchanged except for additive git fields (`git_branch`,
/// `git_dirty`, `worktrees`) computed at response time on each project's
/// `workspace_root`. Fields are additive; clients that don't know them ignore
/// them. Pagination fields `next_cursor`/`has_more` are unchanged.
pub(super) async fn projects_list(
    State(state): State<AppState>,
    Query(q): Query<ProjectsListQuery>,
) -> (StatusCode, Json<serde_json::Value>) {
    let runtime = state.runtime.clone();
    // The listing walks the session store, so it stays off the async workers.
    let page = tokio::task::spawn_blocking(move || {
        runtime.list_projects_page(q.cursor.as_deref(), q.limit)
    });
    match page.await.unwrap_or_else(|error| Err(error.into())) {
        Ok(page) => {
            let folders = page.items.iter().map(|it| it.workspace_root.clone());
            let folders = folders_now(&state.runtime, folders.collect()).await;
            let projects_json = enrich_projects(&page.items, &folders).await;
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "projects": projects_json,
                    "next_cursor": page.next_cursor,
                    "has_more": page.has_more,
                })),
            )
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "ok": false,
                "projects": [],
                "error": e.to_string(),
                "next_cursor": null,
                "has_more": false,
            })),
        ),
    }
}

/// [`ocean_agent::AgentRuntime::folders`], off the async threads: one that waits for a
/// disk that does not answer is lost to the daemon.
pub(super) async fn folders_now(
    runtime: &ocean_agent::AgentRuntime,
    named: Vec<String>,
) -> HashMap<String, Folder> {
    let runtime = runtime.clone();
    let look = tokio::task::spawn_blocking(move || runtime.folders(named));
    look.await.unwrap_or_default()
}

async fn enrich_projects(
    projects: &[Project],
    folders: &HashMap<String, Folder>,
) -> Vec<serde_json::Value> {
    // Enrich concurrently under a small bound so one slow checkout does
    // not serialize the whole page behind it. Handles are awaited in
    // spawn order, so the response preserves the page's newest-first
    // ordering and page size even if a task is lost. Abort-on-drop handles
    // keep running and semaphore-waiting tasks owned by this request.
    let semaphore =
        std::sync::Arc::new(tokio::sync::Semaphore::new(PROJECT_ENRICHMENT_CONCURRENCY));
    let mut handles = Vec::with_capacity(projects.len());
    for p in projects {
        let permit = semaphore.clone().acquire_owned();
        let project = p.clone();
        let folder = folders.get(&p.workspace_root).cloned();
        handles.push(tokio_util::task::AbortOnDropHandle::new(tokio::spawn(
            async move {
                let _permit = permit.await;
                enriched_project_json(&project, folder).await
            },
        )));
    }
    let mut projects_json: Vec<serde_json::Value> = Vec::with_capacity(projects.len());
    for (project, handle) in projects.iter().zip(handles) {
        match handle.await {
            Ok(value) => projects_json.push(value),
            Err(error) => {
                // Enrichment is best-effort additive chrome: degrade to
                // the bare project record instead of failing the page.
                tracing::warn!(
                    reason = "project_enrichment_task_lost",
                    error = %error,
                    "project git enrichment degraded to the bare project record"
                );
                projects_json.push(serde_json::to_value(project).unwrap_or(json!({})));
            }
        }
    }
    projects_json
}

/// Expand ~ → $HOME, create_dir_all, canonicalize. An empty workspace_root passes through
/// unchanged (existing behavior — the project is created with an empty string and the
/// daemon treats it as project-less).
fn made_workspace(named: String) -> Result<String, String> {
    if named.is_empty() {
        return Ok(named);
    }
    let expanded = expand_tilde(&named);
    std::fs::create_dir_all(&expanded)
        .map_err(|error| format!("cannot create workspace directory: {error}"))?;
    try_canonicalize(&expanded)
}

/// `POST /v1/projects` — create a project bound to a directory.
pub(super) async fn project_create(
    State(state): State<AppState>,
    Json(req): Json<CreateProjectRequest>,
) -> (StatusCode, Json<ProjectResponse>) {
    let now = Utc::now().timestamp_millis();

    let named = expand_tilde(&req.workspace_root);
    let made = read_in(std::path::Path::new(&named), move || {
        made_workspace(req.workspace_root)
    });
    let made = made
        .await
        .map_err(|silent| (StatusCode::SERVICE_UNAVAILABLE, silent.to_string()));
    let made = made.and_then(|made| made.map_err(|error| (StatusCode::BAD_REQUEST, error)));
    let workspace_root = match made {
        Ok(root) => root,
        Err((status, error)) => {
            return (
                status,
                Json(ProjectResponse {
                    ok: false,
                    project: None,
                    error: Some(error),
                }),
            );
        }
    };

    let project = Project {
        id: uuid::Uuid::new_v4(),
        name: req.name,
        workspace_root,
        config: req.config,
        created_ms: now,
        updated_ms: now,
        implicit: false,
    };
    let runtime = state.runtime.clone();
    let stored = tokio::task::spawn_blocking(move || runtime.upsert_project(project, now)).await;
    match stored.unwrap_or_else(|error| Err(error.into())) {
        Ok(project) => match publish_extension_project_snapshot(&state).await {
            Ok(()) => (
                StatusCode::CREATED,
                Json(ProjectResponse {
                    ok: true,
                    project: Some(project),
                    error: None,
                }),
            ),
            Err(error) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ProjectResponse {
                    ok: false,
                    project: Some(project),
                    error: Some(error.into()),
                }),
            ),
        },
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ProjectResponse {
                ok: false,
                project: None,
                error: Some(e.to_string()),
            }),
        ),
    }
}

/// Build a project JSON value with live git fields computed on its
/// `workspace_root`. Git is only started for a registered project: there can be
/// many repositories with chats, and the list must not wait for each. Non-repo, a
/// `folder` that is gone or does not answer, or any failure → nulls/empty vec — the
/// surface hides git chrome when the fields are absent.
async fn enriched_project_json(project: &Project, folder: Option<Folder>) -> serde_json::Value {
    let mut j = serde_json::to_value(project).unwrap_or(json!({}));

    let proj_root = &project.workspace_root;
    let root_path = std::path::Path::new(proj_root);

    let folder = folder.filter(|folder| folder.is_checkout);
    j["git_branch"] = json!(folder.as_ref().and_then(|folder| folder.branch.as_ref()));
    let ask_git = folder.is_some() && !project.implicit;

    // -- git_dirty (subprocess, bounded + reaped) ------------------------
    let git_dirty: Option<bool> = if ask_git {
        let result = tokio::time::timeout(
            GIT_ENRICHMENT_TIMEOUT,
            bounded_git_output(["status", "--porcelain"], root_path, GIT_DIRTY_MAX_BYTES),
        )
        .await;
        match result {
            Ok(Ok(out)) if out.status.success() => Some(!out.stdout.is_empty()),
            _ => None,
        }
    } else {
        None
    };
    j["git_dirty"] = json!(git_dirty);

    // -- worktrees (subprocess) ------------------------------------------
    let worktrees: Vec<ocean_agent::WorktreeInfo> = if ask_git {
        discover_project_worktrees(proj_root)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|wt| !wt.prunable && &wt.path != proj_root)
            .map(|wt| ocean_agent::WorktreeInfo {
                path: wt.path,
                branch: wt.branch,
            })
            .collect()
    } else {
        Vec::new()
    };
    j["worktrees"] = serde_json::to_value(&worktrees).unwrap_or(json!([]));

    j
}

/// Ceiling on `git status --porcelain` stdout we are willing to buffer. Dirty
/// state is a single bool, so a page only needs to know whether any bytes
/// arrive; anything pathological is treated like a failed command.
const GIT_DIRTY_MAX_BYTES: usize = 256 * 1024;

/// Ceiling on `git worktree list --porcelain` stdout. A registered project
/// cannot legitimately list worktrees on the order of megabytes.
const GIT_WORKTREE_LIST_MAX_BYTES: usize = 256 * 1024;

/// Ceiling on `git rev-parse --git-common-dir` stdout (one absolute path).
const GIT_COMMON_DIR_MAX_BYTES: usize = 64 * 1024;

/// Run one read-only git invocation and collect its stdout under a byte
/// ceiling.
///
/// The child is `kill_on_drop(true)` with piped stdout and null stdin/stderr,
/// so a timeout (or a dropped future) kills the git process instead of leaving
/// it running after the route returns. Output is read incrementally to EOF
/// with the ceiling checked as bytes arrive, mirroring `github.rs`: a full
/// pipe must not deadlock a valid bounded child, a runaway producer is killed
/// instead of growing memory without bound, and process success stays
/// authoritative. Over-ceiling output is an error so callers degrade to their
/// failure fallback instead of trusting partial bytes.
pub(super) async fn bounded_git_output<I, S>(
    args: I,
    cwd: &std::path::Path,
    max_bytes: usize,
) -> Result<std::process::Output, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let mut command = tokio::process::Command::new("git");
    command
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let mut child = start_in(cwd, command, tokio::process::Command::spawn)
        .await
        .map_err(|e| format!("git command failed to start: {e}"))?;

    let mut stdout = child.stdout.take().expect("git stdout is piped above");
    let mut out_bytes = Vec::with_capacity(256);
    let mut buffer = [0_u8; 512];
    loop {
        // Read at most one byte past the ceiling so the over-ceiling check
        // below always fires for a runaway producer.
        let remaining = (max_bytes + 1).saturating_sub(out_bytes.len());
        if remaining == 0 {
            break;
        }
        let read_capacity = remaining.min(buffer.len());
        let read = tokio::io::AsyncReadExt::read(&mut stdout, &mut buffer[..read_capacity])
            .await
            .map_err(|e| format!("git stdout read failed: {e}"))?;
        if read == 0 {
            break;
        }
        out_bytes.extend_from_slice(&buffer[..read]);
        if out_bytes.len() > max_bytes {
            // An oversized producer is a failed invocation, never trusted
            // output; kill and reap it rather than buffering more.
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err("git output exceeded the bounded collection ceiling".into());
        }
    }
    let status = child
        .wait()
        .await
        .map_err(|e| format!("git command wait failed: {e}"))?;
    Ok(std::process::Output {
        status,
        stdout: out_bytes,
        stderr: Vec::new(),
    })
}

pub(super) async fn discover_project_worktrees(
    project_root: &str,
) -> Result<Vec<DiscoveredWorktree>, String> {
    let out = match tokio::time::timeout(
        GIT_ENRICHMENT_TIMEOUT,
        bounded_git_output(
            ["worktree", "list", "--porcelain"],
            std::path::Path::new(project_root),
            GIT_WORKTREE_LIST_MAX_BYTES,
        ),
    )
    .await
    {
        Ok(result) => result?,
        Err(_) => return Err("git worktree discovery timed out".into()),
    };
    if !out.status.success() {
        return Err("git worktree discovery failed".into());
    }
    Ok(parse_discovered_worktree_list(&String::from_utf8_lossy(
        &out.stdout,
    )))
}

/// Resolve a checkout's canonical Git common directory. Linked worktrees and
/// the registered main checkout must resolve to the same directory.
pub(super) async fn canonical_git_common_dir(
    path: &std::path::Path,
) -> Result<std::path::PathBuf, String> {
    let out = match tokio::time::timeout(
        GIT_ENRICHMENT_TIMEOUT,
        bounded_git_output(
            ["rev-parse", "--path-format=absolute", "--git-common-dir"],
            path,
            GIT_COMMON_DIR_MAX_BYTES,
        ),
    )
    .await
    {
        Ok(result) => result?,
        Err(_) => return Err("git common-dir lookup timed out".into()),
    };
    if !out.status.success() {
        return Err("workspace_root is not a live Git checkout".into());
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let common = raw.trim();
    if common.is_empty() {
        return Err("git common-dir lookup returned no path".into());
    }
    std::fs::canonicalize(common)
        .map_err(|_| "git common-dir is missing or inaccessible".to_string())
}

/// Parse `git worktree list --porcelain`, retaining Git's prunable marker for
/// authorization decisions.
pub(super) fn parse_discovered_worktree_list(raw: &str) -> Vec<DiscoveredWorktree> {
    let mut out = Vec::new();
    let mut current_path: Option<String> = None;
    let mut current_branch: Option<String> = None;
    let mut current_prunable = false;

    let flush = |out: &mut Vec<DiscoveredWorktree>,
                 path: &mut Option<String>,
                 branch: &mut Option<String>,
                 prunable: &mut bool| {
        if let Some(path) = path.take() {
            out.push(DiscoveredWorktree {
                path,
                branch: branch.take(),
                prunable: *prunable,
            });
        }
        *prunable = false;
    };

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            flush(
                &mut out,
                &mut current_path,
                &mut current_branch,
                &mut current_prunable,
            );
            continue;
        }
        if let Some(path) = trimmed.strip_prefix("worktree ") {
            current_path = Some(path.trim().to_string());
        } else if let Some(branch) = trimmed.strip_prefix("branch ") {
            let b = branch.trim();
            current_branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
        } else if trimmed == "prunable" || trimmed.starts_with("prunable ") {
            current_prunable = true;
        }
    }
    flush(
        &mut out,
        &mut current_path,
        &mut current_branch,
        &mut current_prunable,
    );
    out
}

/// Public project response shape: path + branch only. Authorization callers use
/// `parse_discovered_worktree_list` instead.
#[cfg(test)]
pub(super) fn parse_worktree_list(raw: &str) -> Vec<ocean_agent::WorktreeInfo> {
    parse_discovered_worktree_list(raw)
        .into_iter()
        .map(|wt| ocean_agent::WorktreeInfo {
            path: wt.path,
            branch: wt.branch,
        })
        .collect()
}

/// `GET /v1/projects/{id}` — one project plus its sessions (the sessions in the
/// project's `workspace_root` bucket).
pub(super) async fn project_get(
    State(state): State<AppState>,
    Path(id): Path<ProjectId>,
) -> (StatusCode, Json<serde_json::Value>) {
    let runtime = state.runtime.clone();
    // The listing walks the session store, so it stays off the async workers.
    let found = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let Some(project) = runtime.find_project(id)? else {
            return Ok(None);
        };
        let sessions = runtime
            .list_sessions(Some(&project.workspace_root))
            .unwrap_or_default();
        Ok(Some((project, sessions)))
    });
    match found.await.unwrap_or_else(|error| Err(error.into())) {
        Ok(Some((project, sessions))) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "project": project, "sessions": sessions })),
        ),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("unknown project {id}") })),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

/// `PATCH /v1/projects/{id}` — update name and/or config (partial).
pub(super) async fn project_patch(
    State(state): State<AppState>,
    Path(id): Path<ProjectId>,
    Json(req): Json<PatchProjectRequest>,
) -> (StatusCode, Json<ProjectResponse>) {
    let now = Utc::now().timestamp_millis();
    let runtime = state.runtime.clone();
    let existing = tokio::task::spawn_blocking(move || runtime.find_project(id)).await;
    let existing = match existing.unwrap_or_else(|error| Err(error.into())) {
        Ok(Some(p)) if p.implicit => {
            return (
                StatusCode::CONFLICT,
                Json(ProjectResponse {
                    ok: false,
                    project: None,
                    error: Some("register the project first, with POST /v1/projects".into()),
                }),
            )
        }
        Ok(Some(p)) => p,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ProjectResponse {
                    ok: false,
                    project: None,
                    error: Some(format!("unknown project {id}")),
                }),
            )
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ProjectResponse {
                    ok: false,
                    project: None,
                    error: Some(e.to_string()),
                }),
            )
        }
    };
    let updated = Project {
        name: req.name.unwrap_or(existing.name),
        config: req.config.unwrap_or(existing.config),
        ..existing
    };
    let runtime = state.runtime.clone();
    let updated = tokio::task::spawn_blocking(move || runtime.upsert_project(updated, now)).await;
    match updated.unwrap_or_else(|error| Err(error.into())) {
        Ok(project) => match publish_extension_project_snapshot(&state).await {
            Ok(()) => (
                StatusCode::OK,
                Json(ProjectResponse {
                    ok: true,
                    project: Some(project),
                    error: None,
                }),
            ),
            Err(error) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ProjectResponse {
                    ok: false,
                    project: Some(project),
                    error: Some(error.into()),
                }),
            ),
        },
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ProjectResponse {
                ok: false,
                project: None,
                error: Some(e.to_string()),
            }),
        ),
    }
}

/// `DELETE /v1/projects/{id}` — remove a project. Its sessions are NOT deleted;
/// they keep their workspace bucket and simply become project-less.
pub(super) async fn project_delete(
    State(state): State<AppState>,
    Path(id): Path<ProjectId>,
) -> (StatusCode, Json<serde_json::Value>) {
    let runtime = state.runtime.clone();
    let deleted = tokio::task::spawn_blocking(move || runtime.delete_project(id)).await;
    match deleted.unwrap_or_else(|error| Err(error.into())) {
        Ok(true) => match publish_extension_project_snapshot(&state).await {
            Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))),
            Err(error) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "ok": false,
                    "committed": true,
                    "error": error,
                })),
            ),
        },
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("unknown project {id}") })),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        ),
    }
}

#[cfg(test)]
pub(crate) mod implicit_tests;

#[cfg(all(test, unix))]
mod enrichment_tests {
    use super::*;
    use std::{path::PathBuf, time::Duration};

    struct GitFixture {
        root: tempfile::TempDir,
        roots: Vec<PathBuf>,
    }

    impl GitFixture {
        fn new(modes: &[&str]) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let root = tempfile::tempdir().unwrap();
            let script = root.path().join("git");
            std::fs::write(
                &script,
                r#"#!/bin/sh
printf '%s %s\n' "$$" "$1" >> started || exit 1
IFS= read -r mode < mode
case "$mode" in
hang) exec /bin/sleep 300 ;;
large) exec /usr/bin/yes x ;;
exact) printf 1234; exit 0 ;;
esac
case "$1" in
status) printf ' M tracked\n' ;;
worktree) printf 'worktree %s\n\n' "$PWD" ;;
rev-parse) printf '%s/.git\n' "$PWD" ;;
esac
"#,
            )
            .unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
            let roots = modes
                .iter()
                .enumerate()
                .map(|(index, mode)| {
                    let dir = root.path().join(format!("project-{index}"));
                    std::fs::create_dir_all(dir.join(".git")).unwrap();
                    std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
                    std::fs::write(dir.join("mode"), format!("{mode}\n")).unwrap();
                    dir
                })
                .collect();
            Self { root, roots }
        }

        fn projects(&self) -> Vec<Project> {
            self.roots
                .iter()
                .enumerate()
                .map(|(index, root)| Project {
                    id: uuid::Uuid::new_v4(),
                    name: format!("project-{index}"),
                    workspace_root: root.to_string_lossy().into_owned(),
                    config: ProjectConfig::default(),
                    created_ms: index as i64,
                    updated_ms: index as i64,
                    implicit: false,
                })
                .collect()
        }

        fn folders(&self) -> HashMap<String, Folder> {
            let folder = |root: &std::path::PathBuf| Folder {
                path: root.clone(),
                is_checkout: true,
                branch: Some("main".into()),
            };
            let named = |root: &std::path::PathBuf| root.to_string_lossy().into_owned();
            let roots = self.roots.iter();
            roots.map(|root| (named(root), folder(root))).collect()
        }

        fn started(&self) -> Vec<u32> {
            self.roots
                .iter()
                .flat_map(|root| {
                    std::fs::read_to_string(root.join("started"))
                        .unwrap_or_default()
                        .lines()
                        .filter_map(|line| line.split_whitespace().next()?.parse().ok())
                        .collect::<Vec<u32>>()
                })
                .collect()
        }
    }

    fn alive(pid: u32) -> bool {
        std::process::Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    }

    impl Drop for GitFixture {
        fn drop(&mut self) {
            for pid in self.started() {
                if alive(pid) {
                    let _ = std::process::Command::new("/bin/kill")
                        .args(["-KILL", &pid.to_string()])
                        .status();
                }
            }
        }
    }

    /// Waits up to 30 seconds of real time, a tenth of what a hanging git takes to
    /// end by itself. Tokio leaves its paused clock alone while a blocking task
    /// runs, so however slow the machine is, no lookup uses up
    /// `GIT_ENRICHMENT_TIMEOUT` meanwhile.
    async fn await_condition(mut condition: impl FnMut() -> bool) -> bool {
        let start = std::time::Instant::now();
        while !condition() {
            if start.elapsed() > Duration::from_secs(30) {
                return false;
            }
            tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(10)))
                .await
                .unwrap();
        }
        true
    }

    /// Lets the paused clock run on only once `lookup` has started its git: it then
    /// jumps to the end of the time limit.
    async fn time_out<T>(fixture: &GitFixture, lookup: impl std::future::Future<Output = T>) -> T {
        let before = fixture.started().len();
        tokio::pin!(lookup);
        tokio::select! {
            _ = &mut lookup => panic!("the lookup ended before its git started"),
            started = await_condition(|| fixture.started().len() > before) => assert!(started),
        }
        let start = tokio::time::Instant::now();
        let result = lookup.await;
        assert!(start.elapsed() < 2 * GIT_ENRICHMENT_TIMEOUT);
        result
    }

    #[tokio::test(start_paused = true)]
    async fn listing_cancellation_stops_running_and_queued_enrichment() {
        let _guard = crate::tests::process_env_guard_async().await;
        let fixture = GitFixture::new(&["hang"; 8]);
        let _restore = crate::tests::TestEnvRestore::capture(&["PATH"]);
        std::env::set_var("PATH", fixture.root.path());
        let projects = fixture.projects();
        let folders = fixture.folders();
        let task = tokio::spawn(async move { enrich_projects(&projects, &folders).await });
        assert!(await_condition(|| fixture.started().len() == 4).await);
        assert!(fixture.roots[4..]
            .iter()
            .all(|root| !root.join("started").exists()));
        task.abort();
        let _ = task.await;
        let stopped = await_condition(|| fixture.started().iter().all(|pid| !alive(*pid))).await;
        assert!(
            stopped,
            "dropping listing left running git enrichment alive"
        );
        assert_eq!(
            fixture.started().len(),
            4,
            "queued projects launched after cancellation"
        );
        assert!(fixture.roots[4..]
            .iter()
            .all(|root| !root.join("started").exists()));
    }

    #[tokio::test(start_paused = true)]
    async fn listing_keeps_project_order_and_additive_git_fields() {
        let _guard = crate::tests::process_env_guard_async().await;
        let fixture = GitFixture::new(&["normal"; 8]);
        let _restore = crate::tests::TestEnvRestore::capture(&["PATH"]);
        std::env::set_var("PATH", fixture.root.path());
        let projects = fixture.projects();
        let listed = projects.clone();
        let folders = fixture.folders();
        let task = tokio::spawn(async move { enrich_projects(&listed, &folders).await });
        assert!(await_condition(|| task.is_finished()).await);
        let output = task.await.unwrap();
        assert_eq!(output.len(), projects.len());
        for (value, project) in output.iter().zip(projects) {
            assert_eq!(value["id"], project.id.to_string());
            assert_eq!(value["git_branch"], "main");
            assert_eq!(value["git_dirty"], true);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn git_timeouts_kill_children_for_every_lookup() {
        let _guard = crate::tests::process_env_guard_async().await;
        let fixture = GitFixture::new(&["hang"]);
        let _restore = crate::tests::TestEnvRestore::capture(&["PATH"]);
        std::env::set_var("PATH", fixture.root.path());
        let root = &fixture.roots[0];
        let status = tokio::time::timeout(
            GIT_ENRICHMENT_TIMEOUT,
            bounded_git_output(["status", "--porcelain"], root, GIT_DIRTY_MAX_BYTES),
        );
        assert!(time_out(&fixture, status).await.is_err());
        let worktrees = discover_project_worktrees(root.to_str().unwrap());
        assert!(time_out(&fixture, worktrees)
            .await
            .unwrap_err()
            .contains("timed out"));
        let common_dir = canonical_git_common_dir(root);
        assert!(time_out(&fixture, common_dir)
            .await
            .unwrap_err()
            .contains("timed out"));
        assert_eq!(fixture.started().len(), 3);
        assert!(await_condition(|| fixture.started().iter().all(|pid| !alive(*pid))).await);
    }

    #[tokio::test]
    async fn git_output_cap_rejects_overflow_and_accepts_exact_limit() {
        let _guard = crate::tests::process_env_guard_async().await;
        let fixture = GitFixture::new(&["large", "exact"]);
        let _restore = crate::tests::TestEnvRestore::capture(&["PATH"]);
        std::env::set_var("PATH", fixture.root.path());
        let result = tokio::time::timeout(
            Duration::from_secs(30),
            bounded_git_output(["status"], &fixture.roots[0], 4),
        )
        .await
        .unwrap();
        assert!(result.unwrap_err().contains("ceiling"));
        assert!(await_condition(|| fixture.started().iter().all(|pid| !alive(*pid))).await);
        let exact = bounded_git_output(["status"], &fixture.roots[1], 4)
            .await
            .unwrap();
        assert!(exact.status.success());
        assert_eq!(exact.stdout, b"1234");
    }
}
