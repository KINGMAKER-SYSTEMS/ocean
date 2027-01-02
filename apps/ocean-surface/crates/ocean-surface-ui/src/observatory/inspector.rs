use leptos::prelude::*;

use super::domain::{short_id, ExecutionState, ObservatoryState, TruthProvenance};

mod aggregate;
mod empty;
mod identity;
mod layout;
mod model;

#[component]
pub fn ExecutionInspector(
    state: RwSignal<ObservatoryState>,
    selected: RwSignal<Option<String>>,
    open_transcript: Callback<String>,
) -> impl IntoView {
    let compact = layout::compact_layout();
    view! {
        <Show when=move || layout::inspector_visible(
            selected.get().is_some(),
            !state.with(|state| state.nodes.is_empty()),
            compact,
        )>
            <aside
                class="ocean-floor__inspector"
                aria-label="Selected execution inspector"
                on:keydown=move |event| {
                    if closes_inspector(&event.key()) {
                        event.stop_propagation();
                        selected.set(None);
                    }
                }
            >
                {move || {
                    let Some(execution_id) = selected.get() else {
                        // Reducer contract §6.2: nothing selected.
                        return empty::no_selection_inspector().into_any();
                    };
                    let current = state.get();
                    let Some(node) = current.nodes.get(&execution_id).cloned() else {
                        // Reducer contract §6.2: evicted while selected.
                        return empty::empty_inspector(selected).into_any();
                    };
                    // Reducer contract §6.3: an execution the list collapsed
                    // into its aggregate row gets the notice, not details.
                    if aggregate::is_in_aggregate_view(&current.nodes, &execution_id) {
                        return (
                            inspector_head(node.label(), selected),
                            view! { <p role="status">{aggregate::AGGREGATE_VIEW_NOTICE}</p> },
                        )
                            .into_any();
                    }
                    let topology = topology(&current, &node);
                    let parent_label = identity::parent_label(&topology);
                    let turn_label = identity::turn_label(&node.turn_id);
                    let session_id = node.session_id.clone();
                    let transcript_session = session_id.clone();
                    view! {
                        {inspector_head(node.label(), selected)}
                        <div class="ocean-floor__status-line">
                            <span class=format!("ocean-floor__phase is-{}", node.phase.label().replace(' ', "-"))>
                                {node.phase.label()}
                            </span>
                            <span>{truth_label(node.truth)}</span>
                        </div>
                        <dl class="ocean-floor__facts">
                            <div><dt>"Execution"</dt><dd>{short_id(&node.execution_id)}</dd></div>
                            <div><dt>"Root"</dt><dd>{short_id(&node.root_execution_id)}</dd></div>
                            <div><dt>"Parent"</dt><dd>{parent_label}</dd></div>
                            <div><dt>"Session"</dt><dd>{if session_id.is_empty() { "not projected".into() } else { short_id(&session_id) }}</dd></div>
                            <div><dt>"Turn"</dt><dd>{turn_label}</dd></div>
                            <div><dt>"Cursor"</dt><dd>{node.last_cursor}</dd></div>
                            <div><dt>"Model"</dt><dd>{model::model_label(&node)}</dd></div>
                            <div><dt>"Duration"</dt><dd>{duration_label(&node)}</dd></div>
                        </dl>
                        <Show when=move || node.permission_waiting>
                            <div class="ocean-floor__attention-callout" role="status">
                                <strong>"Needs attention"</strong>
                                <span>{node.permission_reason.clone().unwrap_or_else(|| "permission waiting".into())}</span>
                            </div>
                        </Show>
                        <section class="ocean-floor__activity">
                            <h3>"Current activity"</h3>
                            {if node.tools.is_empty() {
                                view! { <p>"No tools in flight."</p> }.into_any()
                            } else {
                                view! {
                                    <ul role="list" aria-label="Current activity">
                                        {node.tools.values().map(|activity| view! {
                                            <li>
                                                <span class="ocean-floor__activity-dot"></span>
                                                <span>{activity.tool_name.clone()}</span>
                                                <code>{format!("@{}", activity.started_cursor)}</code>
                                            </li>
                                        }).collect_view()}
                                    </ul>
                                }.into_any()
                            }}
                        </section>
                        <section class="ocean-floor__activity">
                            <h3>"Topology"</h3>
                            <ul role="list" aria-label="Topology">
                                <li>
                                    <span>"Parent"</span>
                                    {match topology.parent {
                                        Some(link) => topology_link(link, selected).into_any(),
                                        None => view! { <span>"none"</span> }.into_any(),
                                    }}
                                </li>
                                {if topology.children.is_empty() {
                                    view! { <li><span>"Children"</span><span>"none"</span></li> }.into_any()
                                } else {
                                    topology.children.into_iter().map(|link| view! {
                                        <li>
                                            <span>"Child"</span>
                                            {topology_link(link, selected)}
                                        </li>
                                    }).collect_view().into_any()
                                }}
                            </ul>
                        </section>
                        <button
                            class="ocean-floor__transcript-link"
                            type="button"
                            disabled=transcript_session.is_empty()
                            title=if transcript_session.is_empty() { "Session correlation is not available in this projection" } else { "Open the authoritative transcript" }
                            on:click=move |_| open_transcript.run(transcript_session.clone())
                        >"Open transcript"</button>
                    }.into_any()
                }}
            </aside>
        </Show>
    }
}

/// Reducer contract §9.1: Escape inside the inspector closes it like the close button.
fn closes_inspector(key: &str) -> bool {
    key == "Escape"
}

/// The heading row every inspector body shares: kicker, execution label, and
/// the close button Escape mirrors.
fn inspector_head(label: String, selected: RwSignal<Option<String>>) -> impl IntoView {
    view! {
        <div class="ocean-floor__inspector-head">
            <div>
                <span class="ocean-floor__inspector-kicker">"Execution station"</span>
                <h2>{label}</h2>
            </div>
            <button
                class="ocean-floor__icon-button"
                type="button"
                aria-label="close inspector"
                on:click=move |_| selected.set(None)
            >"✕"</button>
        </div>
    }
}

/// One related execution in the Topology section. `navigable` is false when the
/// execution is not in `state.nodes` (evicted or never projected).
#[derive(Debug, Clone, PartialEq, Eq)]
struct TopologyLink {
    execution_id: String,
    label: String,
    navigable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Topology {
    parent: Option<TopologyLink>,
    children: Vec<TopologyLink>,
}

fn topology_link_for(current: &ObservatoryState, execution_id: &str) -> TopologyLink {
    match current.nodes.get(execution_id) {
        Some(related) => TopologyLink {
            execution_id: execution_id.to_string(),
            label: related.label(),
            navigable: true,
        },
        None => TopologyLink {
            execution_id: execution_id.to_string(),
            label: short_id(execution_id),
            navigable: false,
        },
    }
}

/// Parent and children of `node`. The parent comes from the node, or from an
/// edge naming it as child when the node carries none; children are the
/// distinct children of edges whose parent is this execution, ordered by id.
fn topology(current: &ObservatoryState, node: &ExecutionState) -> Topology {
    let parent_id = node
        .parent_execution_id
        .clone()
        .filter(|id| !id.is_empty())
        .or_else(|| {
            current
                .edges
                .values()
                .find(|edge| edge.child_execution_id == node.execution_id)
                .map(|edge| edge.parent_execution_id.clone())
                .filter(|id| !id.is_empty())
        });
    let mut child_ids: Vec<&str> = current
        .edges
        .values()
        .filter(|edge| {
            edge.parent_execution_id == node.execution_id
                && !edge.child_execution_id.is_empty()
                && edge.child_execution_id != node.execution_id
        })
        .map(|edge| edge.child_execution_id.as_str())
        .collect();
    child_ids.sort_unstable();
    child_ids.dedup();
    Topology {
        parent: parent_id.map(|id| topology_link_for(current, &id)),
        children: child_ids
            .into_iter()
            .map(|id| topology_link_for(current, id))
            .collect(),
    }
}

fn topology_link(link: TopologyLink, selected: RwSignal<Option<String>>) -> impl IntoView {
    if link.navigable {
        let target = link.execution_id;
        view! {
            <button
                class="ocean-floor__transcript-link"
                type="button"
                on:click=move |_| selected.set(Some(target.clone()))
            >{link.label}</button>
        }
        .into_any()
    } else {
        view! { <span>{link.label}</span> }.into_any()
    }
}

fn truth_label(truth: TruthProvenance) -> &'static str {
    match truth {
        TruthProvenance::HostObserved => "host observed",
        TruthProvenance::ExtensionAttested => "extension reported",
        TruthProvenance::Derived => "derived",
    }
}

fn duration_label(node: &super::domain::ExecutionState) -> String {
    node.duration_millis
        .map(format_duration)
        .unwrap_or_else(|| {
            if node.phase.is_terminal() {
                "not projected".into()
            } else {
                "in progress".into()
            }
        })
}

fn format_duration(duration_millis: u64) -> String {
    if duration_millis < 1_000 {
        format!("{duration_millis} ms")
    } else {
        format!("{:.1} s", duration_millis as f64 / 1_000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observatory::domain::{ExecutionPhase, ExecutionState, TruthProvenance};

    fn node(phase: ExecutionPhase, duration_millis: Option<u64>) -> ExecutionState {
        ExecutionState {
            execution_id: "execution".into(),
            root_execution_id: "root".into(),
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
            started_at: "2026-07-17T00:00:00Z".into(),
            last_cursor: 1,
            duration_millis,
        }
    }

    fn edge(parent: &str, child: &str) -> crate::observatory::domain::SnapshotEdge {
        crate::observatory::domain::SnapshotEdge {
            edge_id: format!("{parent}>{child}"),
            parent_execution_id: parent.into(),
            child_execution_id: child.into(),
            ..Default::default()
        }
    }

    fn state_with(ids: &[&str], edges: &[(&str, &str)]) -> ObservatoryState {
        let mut state = ObservatoryState::default();
        for id in ids {
            let mut n = node(ExecutionPhase::Running, None);
            n.execution_id = (*id).into();
            state.nodes.insert((*id).into(), n);
        }
        for (p, c) in edges {
            let e = edge(p, c);
            state.edges.insert(e.edge_id.clone(), e);
        }
        state
    }

    #[test]
    fn only_escape_closes_the_inspector() {
        assert!(closes_inspector("Escape"));
        assert!(!closes_inspector("Enter"));
        assert!(!closes_inspector("Tab"));
        assert!(!closes_inspector("escape"));
    }

    #[test]
    fn inspector_section_lists_carry_role_and_accessible_name() {
        let source = include_str!("inspector.rs");
        for name in ["Current activity", "Topology"] {
            let needle = format!("<ul role=\"list\" aria-label=\"{name}\">");
            assert!(source.contains(&needle), "missing labelled list: {name}");
        }
    }

    #[test]
    fn aggregate_notice_is_a_status_and_keeps_the_close_button() {
        let source = include_str!("inspector.rs");
        assert!(source.contains("role=\"status\""));
        assert!(source.contains("aria-label=\"close inspector\""));
        assert!(source.contains("aggregate::AGGREGATE_VIEW_NOTICE"));
    }

    #[test]
    fn topology_links_parent_and_children_present_in_nodes() {
        let state = state_with(
            &["parent", "child-b", "child-a"],
            &[("parent", "child-b"), ("parent", "child-a")],
        );
        let mut child = state.nodes["child-a"].clone();
        child.parent_execution_id = Some("parent".into());
        let up = topology(&state, &child);
        let parent = up.parent.expect("parent link");
        assert_eq!(parent.execution_id, "parent");
        assert!(parent.navigable);
        assert!(up.children.is_empty());

        let down = topology(&state, &state.nodes["parent"]);
        assert!(down.parent.is_none());
        let ids: Vec<_> = down
            .children
            .iter()
            .map(|c| c.execution_id.as_str())
            .collect();
        assert_eq!(ids, ["child-a", "child-b"]);
        assert!(down.children.iter().all(|c| c.navigable));
    }

    #[test]
    fn topology_shows_missing_relatives_by_short_id_without_link() {
        let state = state_with(
            &["mid"],
            &[
                ("a-very-long-evicted-parent", "mid"),
                ("mid", "a-very-long-evicted-child"),
            ],
        );
        let t = topology(&state, &state.nodes["mid"]);
        let parent = t.parent.expect("parent from edge");
        assert!(!parent.navigable);
        assert_eq!(parent.label, "a-very-lon");
        assert_eq!(t.children.len(), 1);
        assert!(!t.children[0].navigable);
        assert_eq!(t.children[0].label, "a-very-lon");
    }

    #[test]
    fn topology_ignores_unrelated_edges_and_duplicates() {
        let state = state_with(&["x", "y", "z"], &[("y", "z")]);
        assert_eq!(topology(&state, &state.nodes["x"]), Topology::default());
        let mut dup = edge("y", "z");
        dup.edge_id = "other".into();
        let mut state = state;
        state.edges.insert(dup.edge_id.clone(), dup);
        assert_eq!(topology(&state, &state.nodes["y"]).children.len(), 1);
    }

    #[test]
    fn absent_duration_never_invents_progress_for_terminal_execution() {
        assert_eq!(
            duration_label(&node(ExecutionPhase::Finished, None)),
            "not projected"
        );
        assert_eq!(
            duration_label(&node(ExecutionPhase::Running, None)),
            "in progress"
        );
    }

    #[test]
    fn truth_label_names_each_provenance() {
        assert_eq!(truth_label(TruthProvenance::HostObserved), "host observed");
        assert_eq!(
            truth_label(TruthProvenance::ExtensionAttested),
            "extension reported"
        );
        assert_eq!(truth_label(TruthProvenance::Derived), "derived");
    }

    #[test]
    fn format_duration_renders_milliseconds_below_one_second_and_seconds_above() {
        assert_eq!(format_duration(0), "0 ms");
        assert_eq!(format_duration(999), "999 ms");
        assert_eq!(format_duration(1_000), "1.0 s");
        assert_eq!(format_duration(1_049), "1.0 s");
        // {:.1} rounds the exact 1.25 half-to-even, so it renders as "1.2 s".
        assert_eq!(format_duration(1_250), "1.2 s");
        assert_eq!(format_duration(61_000), "61.0 s");
    }

    #[test]
    fn format_duration_does_not_panic_on_u64_max() {
        let formatted = format_duration(u64::MAX);
        assert!(formatted.ends_with(" s"));
    }
}
