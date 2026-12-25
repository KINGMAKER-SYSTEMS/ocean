//! The last runs of the hooks, in memory, and what `GET /v1/hooks` says about them.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError},
};

use ocean_hooks::{payload::About, HookEvent, HookRun, HooksConfig, OnFailure};
use serde::{Deserialize, Serialize};

use crate::{AgentRuntime, SettingsProblem};

const KEPT: usize = 200;

/// A run and where it was. No part of it can hold what a hook runs or printed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotedRun {
    /// When it ended.
    pub at_ms: i64,
    #[serde(flatten)]
    pub run: HookRun,
    pub session_id: String,
    /// The turn, or the last one of a chat that is idle.
    pub turn_id: String,
}

/// A hook as anybody may see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedHook {
    pub event: HookEvent,
    /// Its `name`, or its event and place such as `Stop#1`.
    pub name: String,
    #[serde(rename = "match")]
    pub matches: Vec<String>,
    pub on_failure: OnFailure,
    pub enabled: bool,
}

/// The hooks in effect, what is wrong with the others, and the last runs with the
/// newest at the end.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hooks {
    pub hooks: Vec<ListedHook>,
    pub settings_problems: Vec<SettingsProblem>,
    pub runs: Vec<NotedRun>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct HookLog(Arc<Mutex<VecDeque<NotedRun>>>);

impl HookLog {
    pub(crate) fn note(&self, about: &About, runs: &[HookRun]) {
        let at_ms = ocean_protocol::now_ms();
        let mut noted = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        noted.extend(runs.iter().map(|run| NotedRun {
            at_ms,
            run: run.clone(),
            session_id: about.session_id.clone(),
            turn_id: about.turn_id.clone(),
        }));
        let excess = noted.len().saturating_sub(KEPT);
        noted.drain(..excess);
    }

    fn runs(&self) -> Vec<NotedRun> {
        let noted = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        noted.iter().cloned().collect()
    }
}

/// Write what went wrong with a run into the log of the daemon.
pub(crate) fn warn(run: &HookRun) {
    let (hook, event) = (&run.hook, run.event.as_str());
    if let Some(failure) = &run.failure {
        tracing::warn!(%hook, event, %failure, "a hook failed");
    }
    if !run.ignored.is_empty() {
        tracing::warn!(%hook, event, asked_for = ?run.ignored, "a hook asks for something that has no effect");
    }
}

fn listed(config: &HooksConfig) -> Vec<ListedHook> {
    let hooks = HookEvent::ALL.into_iter().flat_map(|event| {
        let hooks = config.labelled(event);
        hooks.map(move |(name, hook)| ListedHook {
            event,
            name,
            matches: hook.matches.clone(),
            on_failure: hook.on_failure,
            enabled: hook.enabled,
        })
    });
    hooks.collect()
}

impl AgentRuntime {
    /// The hooks of the file as it is now, and their last runs.
    pub async fn hooks(&self) -> Hooks {
        let config = self.turn_hooks.now().await;
        Hooks {
            hooks: listed(&config),
            settings_problems: self.turn_hooks.problems(),
            runs: self.turn_hooks.log.runs(),
        }
    }
}
