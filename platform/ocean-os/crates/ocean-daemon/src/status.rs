//! `GET /v1/status`: one answer to whether everything is all right, and what takes up
//! the space. It names no path.

use axum::{extract::State, Json};
use ocean_agent::SettingsProblem;
use ocean_runtime::tools::delete_guard::{self, GuardState};
use serde::Serialize;

use crate::{copies, storage, usage, AppState};

#[derive(Serialize)]
pub(crate) struct Status {
    ok: bool,
    /// Whether nothing needs the owner: `problems` and `settings_problems` are empty.
    all_right: bool,
    rev: &'static str,
    problems: Vec<String>,
    settings_problems: Vec<SettingsProblem>,
    /// `null` until the daemon has looked at the disk for the first time.
    storage: Option<storage::Found>,
}

pub(crate) async fn status(State(state): State<AppState>) -> Json<Status> {
    let (problems, settings_problems) = (problems(), state.runtime.settings_problems());
    Json(Status {
        ok: true,
        all_right: problems.is_empty() && settings_problems.is_empty(),
        rev: crate::short_revision(),
        problems,
        settings_problems,
        storage: storage::last(),
    })
}

/// What needs the owner, as short codes. Only reads what is known already: `/health`
/// has them too, and the watchdog ends a daemon whose `/health` waits.
pub(crate) fn problems() -> Vec<String> {
    let mut problems = copies::problems();
    problems.extend(storage::problems().into_iter().map(str::to_owned));
    problems.extend(usage::problem());
    if delete_guard::status().state == GuardState::Broken {
        problems.push("delete-guard-broken".into());
    }
    problems
}
