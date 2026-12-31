//! Activity pills for execution rows (reducer contract §5.3): one pill per
//! tool in flight, one while a permission waits, one after a model reroute.

use super::domain::ExecutionState;

/// One in-flight activity shown on a running row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivityPill {
    Tool(String),
    Permission,
    ModelRerouted(String),
}

impl ActivityPill {
    /// `🔧 tool_name`, `⚠️ permission` or `🔄 model_name`.
    pub fn label(&self) -> String {
        match self {
            Self::Tool(name) => format!("🔧 {name}"),
            Self::Permission => "⚠️ permission".into(),
            Self::ModelRerouted(model) => format!("🔄 {model}"),
        }
    }
}

/// Pills for one row in display order: every tool in flight (by call id,
/// the order of `tools`), then the permission wait, then the model reroute.
/// Terminal rows show none.
pub fn activity_pills(node: &ExecutionState) -> Vec<ActivityPill> {
    if node.phase.is_terminal() {
        return Vec::new();
    }
    let mut pills: Vec<ActivityPill> = node
        .tools
        .values()
        .map(|tool| ActivityPill::Tool(tool.tool_name.clone()))
        .collect();
    if node.permission_waiting {
        pills.push(ActivityPill::Permission);
    }
    if let Some(model) = node.model_rerouted_to.as_deref() {
        pills.push(ActivityPill::ModelRerouted(model.to_owned()));
    }
    pills
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observatory::domain::{ActivityState, ExecutionPhase};
    use std::collections::BTreeMap;

    fn exec(phase: ExecutionPhase) -> ExecutionState {
        ExecutionState {
            execution_id: "e1".into(),
            root_execution_id: "e1".into(),
            parent_execution_id: None,
            session_id: "s".into(),
            turn_id: "t".into(),
            phase,
            truth: Default::default(),
            labels: Vec::new(),
            tools: BTreeMap::new(),
            permission_waiting: false,
            permission_reason: None,
            model_alias: None,
            model_rerouted_to: None,
            floor_slot: 0,
            started_at: String::new(),
            last_cursor: Default::default(),
            duration_millis: None,
        }
    }

    fn tool(name: &str) -> ActivityState {
        ActivityState {
            tool_name: name.into(),
            started_cursor: Default::default(),
        }
    }

    fn labels(node: &ExecutionState) -> Vec<String> {
        activity_pills(node)
            .iter()
            .map(ActivityPill::label)
            .collect()
    }

    #[test]
    fn running_row_shows_every_tool_then_the_permission_wait() {
        let mut node = exec(ExecutionPhase::Running);
        node.tools.insert("call-1".into(), tool("bash"));
        node.tools.insert("call-2".into(), tool("read"));
        node.permission_waiting = true;
        node.permission_reason = Some("shell".into());
        assert_eq!(
            activity_pills(&node),
            vec![
                ActivityPill::Tool("bash".into()),
                ActivityPill::Tool("read".into()),
                ActivityPill::Permission,
            ]
        );
        assert_eq!(labels(&node), ["🔧 bash", "🔧 read", "⚠️ permission"]);
    }

    #[test]
    fn model_reroute_shows_the_new_model_after_tools() {
        let mut node = exec(ExecutionPhase::Running);
        node.tools.insert("call-1".into(), tool("bash"));
        node.model_rerouted_to = Some("glm-5.4".into());
        assert_eq!(labels(&node), ["🔧 bash", "🔄 glm-5.4"]);
    }

    #[test]
    fn terminal_rows_show_no_pills() {
        for phase in [
            ExecutionPhase::Finished,
            ExecutionPhase::Error,
            ExecutionPhase::Canceled,
            ExecutionPhase::TimedOut,
        ] {
            let mut node = exec(phase);
            node.tools.insert("call-1".into(), tool("bash"));
            node.permission_waiting = true;
            node.model_rerouted_to = Some("glm-5.4".into());
            assert!(activity_pills(&node).is_empty(), "{phase:?}");
        }
    }

    #[test]
    fn idle_running_row_has_no_pills() {
        assert!(activity_pills(&exec(ExecutionPhase::Running)).is_empty());
        assert!(activity_pills(&exec(ExecutionPhase::Admitted)).is_empty());
    }
}
