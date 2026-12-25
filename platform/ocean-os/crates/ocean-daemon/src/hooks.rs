//! `GET /v1/hooks`: the owner's hooks as `ocean.toml` has them now, and their last
//! runs, the newest at the end:
//! `{"hooks":[{"event","name","match","on_failure","enabled"}],"settings_problems":[..],
//! "runs":[{"at_ms","hook","event","subject","result","failure","ignored","took_ms",
//! "session_id","turn_id"}]}`. `settings_problems` has the form it has in `/health`.
//!
//! It is readable like the session listing, so it holds no command and no argument of
//! a hook, and nothing that one printed.

use axum::{extract::State, Json};
use ocean_agent::Hooks;

use crate::AppState;

pub(crate) async fn list(State(state): State<AppState>) -> Json<Hooks> {
    Json(state.runtime.hooks().await)
}
