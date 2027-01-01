use crate::observatory::domain::ExecutionState;

/// Reducer contract §6.1 (Model: alias and any reroute): the Model fact in the
/// inspector. A reroute target joins the alias, stands alone when the snapshot
/// never carried an alias, and neither set reads as "not projected".
pub(super) fn model_label(node: &ExecutionState) -> String {
    match (&node.model_alias, &node.model_rerouted_to) {
        (Some(alias), Some(target)) => format!("{alias} → rerouted to {target}"),
        (None, Some(target)) => format!("rerouted to {target}"),
        (Some(alias), None) => alias.clone(),
        (None, None) => "not projected".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observatory::domain::{ExecutionPhase, TruthProvenance};

    fn node(model_alias: Option<&str>, model_rerouted_to: Option<&str>) -> ExecutionState {
        ExecutionState {
            execution_id: "execution".into(),
            root_execution_id: "root".into(),
            parent_execution_id: None,
            session_id: String::new(),
            turn_id: String::new(),
            phase: ExecutionPhase::Running,
            truth: TruthProvenance::HostObserved,
            labels: vec![],
            tools: Default::default(),
            permission_waiting: false,
            permission_reason: None,
            model_alias: model_alias.map(str::to_string),
            model_rerouted_to: model_rerouted_to.map(str::to_string),
            floor_slot: 0,
            started_at: "2026-07-17T00:00:00Z".into(),
            last_cursor: 1,
            duration_millis: None,
        }
    }

    #[test]
    fn model_label_joins_alias_and_reroute_target() {
        assert_eq!(
            model_label(&node(Some("claude-x"), Some("glm-5.4"))),
            "claude-x → rerouted to glm-5.4"
        );
    }

    #[test]
    fn model_label_shows_reroute_target_without_alias() {
        assert_eq!(
            model_label(&node(None, Some("glm-5.4"))),
            "rerouted to glm-5.4"
        );
    }

    #[test]
    fn model_label_shows_alias_alone_without_reroute() {
        assert_eq!(model_label(&node(Some("claude-x"), None)), "claude-x");
    }

    #[test]
    fn model_label_without_model_or_reroute_is_not_projected() {
        assert_eq!(model_label(&node(None, None)), "not projected");
    }
}
