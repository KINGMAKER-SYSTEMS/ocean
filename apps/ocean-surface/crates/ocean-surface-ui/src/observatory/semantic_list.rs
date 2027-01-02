//! Semantic execution list: pure ordering, grouping and capping of reducer
//! executions (reducer contract §5.1, §5.4) plus the component that renders it.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use leptos::prelude::*;

use super::activity_pills::{activity_pills, ActivityPill};
use super::domain::{short_id, ExecutionPhase, ExecutionState, ObservatoryState};

/// Most rows the list shows; executions past it collapse into one aggregate row.
pub const VISIBLE_ROW_CAP: usize = 500;

/// Text of the empty list (reducer contract §5.5).
pub const EMPTY_LIST_TEXT: &str =
    "No executions to display. The daemon has started. Awaiting agent activity...";

/// Spoken label of the aggregate row, after the overflow count (reducer contract §9.2).
pub const AGGREGATE_ARIA_SUFFIX: &str = "more executions. Select to expand.";

/// Spoken label of the aggregate row's summary for `overflow` hidden executions.
pub fn aggregate_aria_label(overflow: usize) -> String {
    format!("{overflow} {AGGREGATE_ARIA_SUFFIX}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticRow {
    pub execution_id: String,
    /// Nesting depth under the root execution; roots are 0.
    pub depth: usize,
    pub label: String,
    /// Phase text under the label; empty once pills describe the activity.
    pub detail: String,
    /// In-flight activity pills (reducer contract §5.3); empty on terminal rows.
    pub pills: Vec<ActivityPill>,
    pub phase: ExecutionPhase,
    /// A child execution is nested directly under this row (`aria-expanded`).
    pub has_children: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SemanticLayout {
    /// Root trees that still have active work, newest root first.
    pub active: Vec<SemanticRow>,
    /// Trees whose executions are all terminal; shown under "Completed".
    pub completed: Vec<SemanticRow>,
    /// Executions past the cap: id and phase only, never interactive.
    pub overflow: Vec<(String, ExecutionPhase)>,
}

impl SemanticLayout {
    pub fn is_empty(&self) -> bool {
        self.active.is_empty() && self.completed.is_empty() && self.overflow.is_empty()
    }
}

struct Tree<'a> {
    nodes: Vec<(&'a ExecutionState, usize)>,
}

impl Tree<'_> {
    fn has_active(&self) -> bool {
        self.nodes.iter().any(|(node, _)| node.is_active())
    }
}

fn newest_first(a: &ExecutionState, b: &ExecutionState) -> std::cmp::Ordering {
    b.started_at
        .cmp(&a.started_at)
        .then_with(|| a.execution_id.cmp(&b.execution_id))
}

fn active_then_oldest_first(a: &ExecutionState, b: &ExecutionState) -> std::cmp::Ordering {
    a.phase
        .is_terminal()
        .cmp(&b.phase.is_terminal())
        .then_with(|| a.started_at.cmp(&b.started_at))
        .then_with(|| a.execution_id.cmp(&b.execution_id))
}

fn walk<'a>(
    node: &'a ExecutionState,
    depth: usize,
    children: &HashMap<&str, Vec<&'a ExecutionState>>,
    seen: &mut BTreeSet<&'a str>,
    out: &mut Vec<(&'a ExecutionState, usize)>,
) {
    if !seen.insert(node.execution_id.as_str()) {
        return;
    }
    out.push((node, depth));
    if let Some(kids) = children.get(node.execution_id.as_str()) {
        for kid in kids {
            walk(kid, depth + 1, children, seen, out);
        }
    }
}

/// Orders, nests, groups and caps executions. Roots (no parent, or a parent that
/// is not tracked) come newest first; children nest under their parent by
/// `started_at`; active executions precede terminal ones in each group. A root
/// tree whose executions are all terminal goes to `completed`; a terminal root
/// with a still-active descendant stays in `active` so that descendant is not
/// hidden. At most `cap` rows are kept, `active` first; the rest land in
/// `overflow`.
pub fn build_semantic_layout(
    nodes: &BTreeMap<String, ExecutionState>,
    cap: usize,
) -> SemanticLayout {
    let mut children: HashMap<&str, Vec<&ExecutionState>> = HashMap::new();
    let mut roots: Vec<&ExecutionState> = Vec::new();
    for node in nodes.values() {
        match node.parent_execution_id.as_deref() {
            Some(parent) if parent != node.execution_id && nodes.contains_key(parent) => {
                children.entry(parent).or_default().push(node);
            }
            _ => roots.push(node),
        }
    }
    for kids in children.values_mut() {
        kids.sort_by(|a, b| active_then_oldest_first(a, b));
    }
    roots.sort_by(|a, b| newest_first(a, b));

    let mut seen = BTreeSet::new();
    let mut trees = Vec::new();
    for root in roots {
        let mut out = Vec::new();
        walk(root, 0, &children, &mut seen, &mut out);
        trees.push(Tree { nodes: out });
    }
    // Parent cycles are unreachable from any root; surface them as roots.
    let mut stray: Vec<&ExecutionState> = nodes
        .values()
        .filter(|node| !seen.contains(node.execution_id.as_str()))
        .collect();
    stray.sort_by(|a, b| newest_first(a, b));
    for node in stray {
        let mut out = Vec::new();
        walk(node, 0, &children, &mut seen, &mut out);
        if !out.is_empty() {
            trees.push(Tree { nodes: out });
        }
    }

    let (mut active_trees, completed_trees): (Vec<_>, Vec<_>) =
        trees.into_iter().partition(Tree::has_active);
    // Stable: roots keep newest-first order, active roots ahead of terminal ones.
    active_trees.sort_by_key(|tree| tree.nodes[0].0.phase.is_terminal());

    let mut layout = SemanticLayout::default();
    let mut shown = 0_usize;
    for (trees, completed) in [(active_trees, false), (completed_trees, true)] {
        for (node, depth, has_children) in trees.into_iter().flat_map(|tree| {
            // Pre-order: a node has children when the next one sits deeper.
            let deeper: Vec<bool> = (0..tree.nodes.len())
                .map(|i| {
                    tree.nodes
                        .get(i + 1)
                        .is_some_and(|next| next.1 > tree.nodes[i].1)
                })
                .collect();
            tree.nodes
                .into_iter()
                .zip(deeper)
                .map(|((node, depth), has_children)| (node, depth, has_children))
        }) {
            if shown >= cap {
                layout
                    .overflow
                    .push((node.execution_id.clone(), node.phase));
                continue;
            }
            shown += 1;
            let row = SemanticRow {
                execution_id: node.execution_id.clone(),
                depth,
                label: node.label(),
                detail: node_detail(node),
                pills: activity_pills(node),
                phase: node.phase,
                has_children,
            };
            if completed {
                layout.completed.push(row);
            } else {
                layout.active.push(row);
            }
        }
    }
    layout
}

/// Phase text for the row. A running row that shows activity pills carries
/// only the phase; the pills name the tools, the permission wait and any
/// model reroute, so the text does not repeat the first of them.
fn node_detail(node: &ExecutionState) -> String {
    match node.phase {
        ExecutionPhase::Admitted => "admitted".into(),
        ExecutionPhase::Running => "running".into(),
        ExecutionPhase::Finished => "execution complete".into(),
        ExecutionPhase::Error => "execution error".into(),
        ExecutionPhase::Canceled => "interrupted".into(),
        ExecutionPhase::TimedOut => "timed out".into(),
    }
}

/// `aria-level` is 1-based; roots are depth 0 (reducer contract §9.2).
fn aria_level(depth: usize) -> usize {
    depth + 1
}

/// List badge text for a phase (reducer contract §5.2). Only this list uses
/// these words; the scene, shelf, inspector and `row_key` keep
/// `ExecutionPhase::label`.
fn phase_badge(phase: ExecutionPhase) -> &'static str {
    match phase {
        ExecutionPhase::Admitted => "ADMITTED",
        ExecutionPhase::Running => "RUNNING",
        ExecutionPhase::Finished => "FINISHED",
        ExecutionPhase::Error => "ERROR",
        ExecutionPhase::Canceled => "CANCELED",
        ExecutionPhase::TimedOut => "TIMEOUT",
    }
}

/// Screen-reader name of the phase badge, e.g. `Phase: Running` (§9.2).
fn phase_aria_label(phase: ExecutionPhase) -> String {
    let badge = phase_badge(phase).to_lowercase();
    let mut chars = badge.chars();
    let head: String = chars
        .next()
        .into_iter()
        .flat_map(char::to_uppercase)
        .collect();
    format!("Phase: {head}{}", chars.as_str())
}

/// Row to focus after `key` while row `current` of `len` has focus (§9.1).
/// Arrows stop at the ends; with no focused row, ↓ starts at the first and ↑ at
/// the last. Other keys keep focus where it is.
fn focus_target(current: Option<usize>, len: usize, key: &str) -> Option<usize> {
    if len == 0 {
        return None;
    }
    match (key, current) {
        ("ArrowDown", Some(i)) => Some((i + 1).min(len - 1)),
        ("ArrowDown", None) => Some(0),
        ("ArrowUp", Some(i)) => Some(i.saturating_sub(1)),
        ("ArrowUp", None) => Some(len - 1),
        _ => None,
    }
}

/// Moves focus between the tree's visible rows on ↑/↓; Enter on a focused row
/// is the button's own click.
fn on_tree_keydown(ev: web_sys::KeyboardEvent) {
    use wasm_bindgen::JsCast;
    let key = ev.key();
    if key != "ArrowDown" && key != "ArrowUp" {
        return;
    }
    let Some(tree) = ev
        .current_target()
        .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
    else {
        return;
    };
    let Ok(items) = tree.query_selector_all("[role=\"treeitem\"]") else {
        return;
    };
    let active = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.active_element());
    let current = active.and_then(|active| {
        (0..items.length()).find(|&i| items.item(i).is_some_and(|item| item == *active.as_ref()))
    });
    let Some(next) = focus_target(current.map(|i| i as usize), items.length() as usize, &key)
    else {
        return;
    };
    ev.prevent_default();
    if let Some(row) = items
        .item(next as u32)
        .and_then(|item| item.dyn_into::<web_sys::HtmlElement>().ok())
    {
        let _ = row.focus();
    }
}

fn row_view(row: SemanticRow, selected: RwSignal<Option<String>>) -> impl IntoView {
    let execution_id = row.execution_id.clone();
    let selected_id = row.execution_id.clone();
    let phase = row.phase;
    let level = aria_level(row.depth);
    let expanded = row.has_children.then_some("true");
    let selected_flag = row.execution_id.clone();
    let detail = row.detail;
    let pills: Vec<String> = row.pills.iter().map(ActivityPill::label).collect();
    view! {
        <li role="none" style=format!("--ocean-floor-depth: {}", row.depth)>
            <button
                type="button"
                role="treeitem"
                attr:aria-level=level.to_string()
                aria-expanded=expanded
                aria-selected=move || (selected.get().as_deref() == Some(selected_flag.as_str())).to_string()
                class="ocean-floor__execution-row"
                class:is-selected=move || selected.get().as_deref() == Some(selected_id.as_str())
                on:click=move |_| selected.set(Some(execution_id.clone()))
            >
                <span class=format!("ocean-floor__lamp is-{}", phase.label().replace(' ', "-")) aria-hidden="true"></span>
                <span class="ocean-floor__execution-copy">
                    <strong>{row.label}</strong>
                    <span>{detail}</span>
                </span>
                <span class="ocean-floor__activity-pills">
                    {pills
                        .into_iter()
                        .map(|pill| view! { <span class="ocean-floor__pill">{pill}</span> })
                        .collect_view()}
                </span>
                <span class="ocean-floor__phase-label" role="img" aria-label=phase_aria_label(phase)>{phase_badge(phase)}</span>
            </button>
        </li>
    }
}

fn row_key(row: &SemanticRow) -> String {
    format!(
        "{}|{}|{}|{}|{}|{}",
        row.execution_id,
        row.depth,
        row.phase.label(),
        row.label,
        row.detail,
        row.pills
            .iter()
            .map(ActivityPill::label)
            .collect::<Vec<_>>()
            .join(",")
    )
}

#[component]
pub fn SemanticExecutionList(
    state: RwSignal<ObservatoryState>,
    selected: RwSignal<Option<String>>,
) -> impl IntoView {
    let layout = Memo::new(move |_| build_semantic_layout(&state.get().nodes, VISIBLE_ROW_CAP));
    let active = move || layout.get().active;
    let completed = move || layout.get().completed;
    view! {
        <div class="ocean-floor__semantic" aria-label="Execution list">
            <div class="ocean-floor__semantic-head">
                <h2>"Executions"</h2>
                <span>{move || format!("{} tracked", state.get().nodes.len())}</span>
            </div>
            <Show
                when=move || !layout.get().is_empty()
                fallback=|| view! {
                    <div class="ocean-floor__empty">
                        <span>{EMPTY_LIST_TEXT}</span>
                    </div>
                }
            >
                <ul
                    class="ocean-floor__execution-list"
                    role="tree"
                    aria-label="Active executions"
                    on:keydown=on_tree_keydown
                >
                    <For
                        each=active
                        key=row_key
                        children=move |row| row_view(row, selected)
                    />
                </ul>
                <Show when=move || !layout.get().completed.is_empty()>
                    <details class="ocean-floor__completed">
                        <summary>{move || format!("Completed ({})", layout.get().completed.len())}</summary>
                        <ul
                            class="ocean-floor__execution-list"
                            role="tree"
                            aria-label="Completed executions"
                            on:keydown=on_tree_keydown
                        >
                            <For
                                each=completed
                                key=row_key
                                children=move |row| row_view(row, selected)
                            />
                        </ul>
                    </details>
                </Show>
                <Show when=move || !layout.get().overflow.is_empty()>
                    <details class="ocean-floor__aggregate">
                        <summary aria-label=move || aggregate_aria_label(layout.get().overflow.len())>
                            {move || format!("+ {} more executions — aggregate view only", layout.get().overflow.len())}
                        </summary>
                        <ul class="ocean-floor__aggregate-list">
                            {move || layout.get().overflow.into_iter().map(|(id, phase)| view! {
                                <li>
                                    <code>{short_id(&id)}</code>
                                    <span>{phase_badge(phase)}</span>
                                </li>
                            }).collect_view()}
                        </ul>
                    </details>
                </Show>
            </Show>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observatory::domain::{ActivityState, TruthProvenance};

    fn exec(
        id: &str,
        parent: Option<&str>,
        phase: ExecutionPhase,
        started: &str,
    ) -> ExecutionState {
        ExecutionState {
            execution_id: id.into(),
            root_execution_id: parent.unwrap_or(id).into(),
            parent_execution_id: parent.map(Into::into),
            session_id: String::new(),
            turn_id: String::new(),
            phase,
            truth: TruthProvenance::HostObserved,
            labels: vec![id.into()],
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

    #[test]
    fn contract_strings_are_pinned() {
        assert_eq!(
            EMPTY_LIST_TEXT,
            "No executions to display. The daemon has started. Awaiting agent activity..."
        );
        assert_eq!(
            aggregate_aria_label(3),
            "3 more executions. Select to expand."
        );
        let nodes = map((0..VISIBLE_ROW_CAP + 3)
            .map(|i| {
                exec(
                    &format!("e{i:04}"),
                    None,
                    ExecutionPhase::Finished,
                    "2026-07-17T00:00:00Z",
                )
            })
            .collect());
        let layout = build_semantic_layout(&nodes, VISIBLE_ROW_CAP);
        assert_eq!(
            aggregate_aria_label(layout.overflow.len()),
            "3 more executions. Select to expand."
        );
    }

    fn map(items: Vec<ExecutionState>) -> BTreeMap<String, ExecutionState> {
        items
            .into_iter()
            .map(|n| (n.execution_id.clone(), n))
            .collect()
    }

    fn ids(rows: &[SemanticRow]) -> Vec<(&str, usize)> {
        rows.iter()
            .map(|r| (r.execution_id.as_str(), r.depth))
            .collect()
    }

    #[test]
    fn running_root_nests_children_and_finished_root_is_completed() {
        let nodes = map(vec![
            exec(
                "done",
                None,
                ExecutionPhase::Finished,
                "2026-07-17T00:05:00Z",
            ),
            exec(
                "root",
                None,
                ExecutionPhase::Running,
                "2026-07-17T00:00:00Z",
            ),
            exec(
                "kid-b",
                Some("root"),
                ExecutionPhase::Running,
                "2026-07-17T00:02:00Z",
            ),
            exec(
                "kid-a",
                Some("root"),
                ExecutionPhase::Running,
                "2026-07-17T00:01:00Z",
            ),
        ]);
        let layout = build_semantic_layout(&nodes, VISIBLE_ROW_CAP);
        assert_eq!(
            ids(&layout.active),
            [("root", 0), ("kid-a", 1), ("kid-b", 1)]
        );
        assert_eq!(ids(&layout.completed), [("done", 0)]);
        assert!(layout.overflow.is_empty());
    }

    #[test]
    fn roots_newest_first_and_active_children_before_terminal() {
        let nodes = map(vec![
            exec("old", None, ExecutionPhase::Running, "2026-07-17T00:00:00Z"),
            exec(
                "new",
                None,
                ExecutionPhase::Admitted,
                "2026-07-17T01:00:00Z",
            ),
            exec(
                "old-done",
                Some("old"),
                ExecutionPhase::Finished,
                "2026-07-17T00:01:00Z",
            ),
            exec(
                "old-run",
                Some("old"),
                ExecutionPhase::Running,
                "2026-07-17T00:02:00Z",
            ),
        ]);
        let layout = build_semantic_layout(&nodes, VISIBLE_ROW_CAP);
        assert_eq!(
            ids(&layout.active),
            [("new", 0), ("old", 0), ("old-run", 1), ("old-done", 1)]
        );
    }

    #[test]
    fn rows_with_nested_children_are_marked_and_levels_follow_depth() {
        let nodes = map(vec![
            exec(
                "root",
                None,
                ExecutionPhase::Running,
                "2026-01-01T00:00:03Z",
            ),
            exec(
                "kid",
                Some("root"),
                ExecutionPhase::Running,
                "2026-01-01T00:00:04Z",
            ),
            exec(
                "leaf",
                Some("kid"),
                ExecutionPhase::Admitted,
                "2026-01-01T00:00:05Z",
            ),
            exec(
                "solo",
                None,
                ExecutionPhase::Running,
                "2026-01-01T00:00:01Z",
            ),
        ]);
        let layout = build_semantic_layout(&nodes, VISIBLE_ROW_CAP);
        let flags: Vec<(&str, usize, bool)> = layout
            .active
            .iter()
            .map(|r| (r.execution_id.as_str(), aria_level(r.depth), r.has_children))
            .collect();
        assert_eq!(
            flags,
            [
                ("root", 1, true),
                ("kid", 2, true),
                ("leaf", 3, false),
                ("solo", 1, false)
            ]
        );
    }

    #[test]
    fn phase_badge_label_names_the_phase() {
        assert_eq!(phase_badge(ExecutionPhase::Admitted), "ADMITTED");
        assert_eq!(phase_badge(ExecutionPhase::Running), "RUNNING");
        assert_eq!(phase_badge(ExecutionPhase::Finished), "FINISHED");
        assert_eq!(phase_badge(ExecutionPhase::Error), "ERROR");
        assert_eq!(phase_badge(ExecutionPhase::Canceled), "CANCELED");
        assert_eq!(phase_badge(ExecutionPhase::TimedOut), "TIMEOUT");
        assert_eq!(
            phase_aria_label(ExecutionPhase::Admitted),
            "Phase: Admitted"
        );
        assert_eq!(phase_aria_label(ExecutionPhase::Running), "Phase: Running");
        assert_eq!(
            phase_aria_label(ExecutionPhase::Finished),
            "Phase: Finished"
        );
        assert_eq!(phase_aria_label(ExecutionPhase::Error), "Phase: Error");
        assert_eq!(
            phase_aria_label(ExecutionPhase::Canceled),
            "Phase: Canceled"
        );
        assert_eq!(phase_aria_label(ExecutionPhase::TimedOut), "Phase: Timeout");
    }

    #[test]
    fn arrows_move_focus_to_adjacent_rows_and_stop_at_the_ends() {
        assert_eq!(focus_target(Some(0), 3, "ArrowDown"), Some(1));
        assert_eq!(focus_target(Some(2), 3, "ArrowDown"), Some(2));
        assert_eq!(focus_target(Some(2), 3, "ArrowUp"), Some(1));
        assert_eq!(focus_target(Some(0), 3, "ArrowUp"), Some(0));
        assert_eq!(focus_target(None, 3, "ArrowDown"), Some(0));
        assert_eq!(focus_target(None, 3, "ArrowUp"), Some(2));
        assert_eq!(focus_target(Some(0), 0, "ArrowDown"), None);
        assert_eq!(focus_target(Some(0), 3, "Enter"), None);
    }

    fn pills(rows: &[SemanticRow], id: &str) -> Vec<String> {
        rows.iter()
            .filter(|row| row.execution_id == id)
            .flat_map(|row| row.pills.iter().map(ActivityPill::label))
            .collect()
    }

    #[test]
    fn running_rows_carry_activity_pills_and_finished_rows_none() {
        let mut nodes = map(vec![
            exec(
                "busy",
                None,
                ExecutionPhase::Running,
                "2026-07-17T00:00:00Z",
            ),
            exec(
                "done",
                None,
                ExecutionPhase::Finished,
                "2026-07-17T00:01:00Z",
            ),
        ]);
        let busy = nodes.get_mut("busy").expect("busy row");
        busy.tools.insert(
            "call-1".into(),
            ActivityState {
                tool_name: "bash".into(),
                started_cursor: 1,
            },
        );
        busy.tools.insert(
            "call-2".into(),
            ActivityState {
                tool_name: "read".into(),
                started_cursor: 2,
            },
        );
        busy.permission_waiting = true;
        let done = nodes.get_mut("done").expect("done row");
        done.tools.insert(
            "call-1".into(),
            ActivityState {
                tool_name: "bash".into(),
                started_cursor: 1,
            },
        );
        done.permission_waiting = true;
        done.model_rerouted_to = Some("glm-5.4".into());
        let layout = build_semantic_layout(&nodes, VISIBLE_ROW_CAP);
        assert_eq!(
            pills(&layout.active, "busy"),
            ["🔧 bash", "🔧 read", "⚠️ permission"]
        );
        assert_eq!(layout.active[0].detail, "running");
        assert!(pills(&layout.completed, "done").is_empty());
        assert_eq!(layout.completed[0].detail, "execution complete");
    }

    #[test]
    fn terminal_root_with_active_child_stays_visible_after_active_roots() {
        let nodes = map(vec![
            exec("t", None, ExecutionPhase::Finished, "2026-07-17T02:00:00Z"),
            exec(
                "t-kid",
                Some("t"),
                ExecutionPhase::Running,
                "2026-07-17T02:01:00Z",
            ),
            exec("a", None, ExecutionPhase::Running, "2026-07-17T01:00:00Z"),
        ]);
        let layout = build_semantic_layout(&nodes, VISIBLE_ROW_CAP);
        assert_eq!(ids(&layout.active), [("a", 0), ("t", 0), ("t-kid", 1)]);
        assert!(layout.completed.is_empty());
    }

    #[test]
    fn orphan_and_cyclic_executions_are_not_dropped() {
        let nodes = map(vec![
            exec(
                "orphan",
                Some("missing"),
                ExecutionPhase::Running,
                "2026-07-17T00:00:00Z",
            ),
            exec(
                "x",
                Some("y"),
                ExecutionPhase::Running,
                "2026-07-17T00:01:00Z",
            ),
            exec(
                "y",
                Some("x"),
                ExecutionPhase::Running,
                "2026-07-17T00:02:00Z",
            ),
        ]);
        let layout = build_semantic_layout(&nodes, VISIBLE_ROW_CAP);
        assert_eq!(layout.active.len(), 3);
    }

    #[test]
    fn over_cap_keeps_500_rows_and_lists_the_rest_as_overflow() {
        let nodes = map((0..520)
            .map(|i| {
                exec(
                    &format!("e{i:03}"),
                    None,
                    ExecutionPhase::Running,
                    &format!("2026-07-17T00:{:02}:{:02}Z", i / 60, i % 60),
                )
            })
            .collect());
        let layout = build_semantic_layout(&nodes, VISIBLE_ROW_CAP);
        assert_eq!(layout.active.len(), 500);
        assert_eq!(layout.overflow.len(), 20);
        assert_eq!(
            layout.overflow[0],
            ("e019".to_string(), ExecutionPhase::Running)
        );
        assert_eq!(layout.active[0].execution_id, "e519");
    }

    #[test]
    fn cap_drops_completed_rows_before_active_rows() {
        let nodes = map(vec![
            exec("a", None, ExecutionPhase::Running, "2026-07-17T00:00:00Z"),
            exec("d", None, ExecutionPhase::Finished, "2026-07-17T00:01:00Z"),
        ]);
        let layout = build_semantic_layout(&nodes, 1);
        assert_eq!(ids(&layout.active), [("a", 0)]);
        assert!(layout.completed.is_empty());
        assert_eq!(
            layout.overflow,
            [("d".to_string(), ExecutionPhase::Finished)]
        );
    }
}
