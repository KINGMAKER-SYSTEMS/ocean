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
    /// A sentence for each of them, for a person.
    messages: Vec<String>,
    /// `null` until the daemon has looked at the disk for the first time.
    storage: Option<storage::Found>,
}

pub(crate) async fn status(State(state): State<AppState>) -> Json<Status> {
    let (problems, settings_problems) = (problems(), state.runtime.settings_problems());
    let in_words = problems.iter().map(|code| sentence(code).to_owned());
    let settings = settings_problems.iter().map(|problem| {
        let turns = if problem.refuses_turns {
            "No turn starts because of a mistake in ocean.toml"
        } else {
            "A part of ocean.toml is not in effect"
        };
        format!("{turns}: {problem}.")
    });
    let messages = in_words.chain(settings).collect();
    Json(Status {
        ok: true,
        all_right: problems.is_empty() && settings_problems.is_empty(),
        rev: crate::short_revision(),
        problems,
        settings_problems,
        messages,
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

/// What a code of [`problems`] means and what to do about it.
fn sentence(code: &str) -> &str {
    match code {
        "copy-failed" => {
            "Ocean could not copy its data, or not all of it. The older copies are still there."
        }
        "second-disk-failed" => {
            "Today's copy is not on the second disk. Check that the disk is connected and has room."
        }
        "disk-low" => "Less than 5 GB are free on the disk, so Ocean copies its data only once a day.",
        "storage-limit" => {
            "Ocean's own data is over its limit, and what is left of it cannot be deleted yet."
        }
        "usage-not-saved" => "What requests to models use is not written down at the moment.",
        "delete-guard-broken" => {
            "The delete guard does not work, so no command runs. See \"When it is broken\" in OPERATIONS.md."
        }
        code => code,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_documented_code_has_a_sentence() {
        let page = include_str!("../../../docs/OPERATIONS.md");
        let (_, codes) = page.split_once("### Codes for what is wrong").unwrap();
        let (codes, _) = codes.split_once("\n### ").unwrap();
        let rows = codes.lines().filter_map(|row| row.strip_prefix("| `"));
        let codes: Vec<_> = rows.filter_map(|row| row.split('`').next()).collect();
        assert_eq!(codes.len(), 6, "{codes:?}");
        for code in codes {
            let words = sentence(code);
            assert!(
                words.ends_with('.') && words.contains(' '),
                "{code}: {words}"
            );
        }
    }
}
