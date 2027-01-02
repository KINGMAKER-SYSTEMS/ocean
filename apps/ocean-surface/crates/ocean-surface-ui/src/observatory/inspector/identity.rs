//! Identity fact labels (reducer contract §6.1): parent and turn IDs.

use super::{short_id, Topology};

const NOT_PROJECTED: &str = "not projected";

/// Short id of the parent execution, or "none" for a root.
pub(super) fn parent_label(topology: &Topology) -> String {
    topology
        .parent
        .as_ref()
        .map_or_else(|| "none".into(), |link| short_id(&link.execution_id))
}

/// Short id of the turn, or "not projected" when the projection carries none.
pub(super) fn turn_label(turn_id: &str) -> String {
    if turn_id.is_empty() {
        NOT_PROJECTED.into()
    } else {
        short_id(turn_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observatory::inspector::TopologyLink;

    fn with_parent(id: &str) -> Topology {
        Topology {
            parent: Some(TopologyLink {
                execution_id: id.into(),
                label: "label".into(),
                navigable: true,
            }),
            children: vec![],
        }
    }

    #[test]
    fn root_execution_shows_parent_none() {
        assert_eq!(parent_label(&Topology::default()), "none");
    }

    #[test]
    fn child_execution_shows_parent_short_id() {
        assert_eq!(
            parent_label(&with_parent("a-very-long-parent-id")),
            "a-very-lon"
        );
        assert_eq!(parent_label(&with_parent("parent")), "parent");
    }

    #[test]
    fn turn_shows_short_id_or_not_projected() {
        assert_eq!(turn_label(""), "not projected");
        assert_eq!(turn_label("a-very-long-turn-id"), "a-very-lon");
        assert_eq!(turn_label("turn-1"), "turn-1");
    }
}
