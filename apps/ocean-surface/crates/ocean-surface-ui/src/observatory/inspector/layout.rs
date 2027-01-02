//! Inspector visibility (reducer contract §6.2, §7.1, §8.2). Wide layouts keep
//! the panel in place with the empty text when nothing is selected; the compact
//! layout's full-width overlay stays hidden until an execution is selected.

/// The same query as the compact block in `styles/observatory.css`.
const COMPACT_QUERY: &str = "(max-width: 760px), (pointer: coarse)";

pub(super) fn compact_layout() -> bool {
    web_sys::window()
        .and_then(|window| window.match_media(COMPACT_QUERY).ok())
        .flatten()
        .map(|query| query.matches())
        .unwrap_or(false)
}

/// Whether the inspector panel is rendered. With no executions on the floor it
/// stays hidden (§7.1), as does a compact overlay with nothing selected (§8.2).
pub(super) fn inspector_visible(selected: bool, has_nodes: bool, compact: bool) -> bool {
    selected || (!compact && has_nodes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_with_executions_and_no_selection_shows_the_inspector() {
        assert!(inspector_visible(false, true, false));
    }

    #[test]
    fn compact_with_no_selection_shows_no_inspector() {
        assert!(!inspector_visible(false, true, true));
    }

    #[test]
    fn empty_floor_with_no_selection_shows_no_inspector() {
        assert!(!inspector_visible(false, false, false));
        assert!(!inspector_visible(false, false, true));
    }

    #[test]
    fn a_selection_shows_the_inspector_in_every_layout() {
        assert!(inspector_visible(true, true, false));
        assert!(inspector_visible(true, true, true));
        assert!(inspector_visible(true, false, true));
    }
}
