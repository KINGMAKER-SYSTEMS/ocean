use std::collections::BTreeMap;

use crate::observatory::domain::ExecutionState;
use crate::observatory::semantic_list::{build_semantic_layout, VISIBLE_ROW_CAP};

/// Reducer contract §6.3: shown in place of the detail view when the selected
/// execution sits in the semantic list's aggregate row.
pub(super) const AGGREGATE_VIEW_NOTICE: &str = "This execution is in the aggregate view. Full details are not available because the visible execution limit has been reached. Consider filtering to narrow the set.";

/// True when the semantic list collapsed `execution_id` into its aggregate row:
/// the visible cap is full and this execution sits past it.
pub(super) fn is_in_aggregate_view(
    nodes: &BTreeMap<String, ExecutionState>,
    execution_id: &str,
) -> bool {
    build_semantic_layout(nodes, VISIBLE_ROW_CAP)
        .overflow
        .iter()
        .any(|(id, _)| id == execution_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observatory::domain::{ExecutionPhase, TruthProvenance};

    fn exec(id: &str, phase: ExecutionPhase, started: &str) -> ExecutionState {
        ExecutionState {
            execution_id: id.into(),
            root_execution_id: id.into(),
            parent_execution_id: None,
            session_id: String::new(),
            turn_id: String::new(),
            phase,
            truth: TruthProvenance::HostObserved,
            labels: vec![],
            tools: Default::default(),
            permission_waiting: false,
            permission_reason: None,
            model_alias: None,
            model_rerouted_to: None,
            floor_slot: 0,
            started_at: started.into(),
            last_cursor: 1,
            duration_millis: None,
        }
    }

    fn nodes_running(count: usize, hour: u32) -> BTreeMap<String, ExecutionState> {
        let mut nodes = BTreeMap::new();
        for i in 0..count {
            let id = format!("e{i:03}");
            let started = format!("2026-07-17T{hour:02}:{:02}:{:02}Z", i / 60, i % 60);
            nodes.insert(id.clone(), exec(&id, ExecutionPhase::Running, &started));
        }
        nodes
    }

    #[test]
    fn overflow_ids_are_in_aggregate_view_active_and_completed_ids_are_not() {
        // 520 nodes: 300 active roots fill in ahead of 220 terminal roots, so
        // 500 rows stay visible and the 20 oldest terminal roots overflow.
        let mut nodes = nodes_running(300, 0);
        for i in 0..220 {
            let id = format!("f{i:03}");
            let started = format!("2026-07-17T01:{:02}:{:02}Z", i / 60, i % 60);
            nodes.insert(id.clone(), exec(&id, ExecutionPhase::Finished, &started));
        }
        assert_eq!(nodes.len(), 520);
        let layout = build_semantic_layout(&nodes, VISIBLE_ROW_CAP);
        assert_eq!(layout.active.len(), 300);
        assert_eq!(layout.completed.len(), 200);
        assert_eq!(layout.overflow.len(), 20);
        for (id, _) in &layout.overflow {
            assert!(is_in_aggregate_view(&nodes, id), "overflow id {id}");
        }
        for row in layout.active.iter().chain(&layout.completed) {
            assert!(
                !is_in_aggregate_view(&nodes, &row.execution_id),
                "visible id {}",
                row.execution_id
            );
        }
    }

    #[test]
    fn under_the_cap_no_execution_is_in_aggregate_view() {
        let nodes = nodes_running(10, 0);
        assert!(build_semantic_layout(&nodes, VISIBLE_ROW_CAP)
            .overflow
            .is_empty());
        for id in nodes.keys() {
            assert!(!is_in_aggregate_view(&nodes, id), "id {id}");
        }
    }

    #[test]
    fn unknown_execution_id_is_never_in_aggregate_view() {
        let nodes = nodes_running(520, 0);
        assert!(!build_semantic_layout(&nodes, VISIBLE_ROW_CAP)
            .overflow
            .is_empty());
        assert!(!is_in_aggregate_view(&nodes, "unknown-execution"));
    }

    #[test]
    fn notice_text_matches_reducer_contract_section_6_3() {
        assert_eq!(
            AGGREGATE_VIEW_NOTICE,
            "This execution is in the aggregate view. Full details are not available because the visible execution limit has been reached. Consider filtering to narrow the set."
        );
    }
}
