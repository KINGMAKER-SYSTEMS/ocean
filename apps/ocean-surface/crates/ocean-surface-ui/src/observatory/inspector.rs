use leptos::prelude::*;

use super::domain::{short_id, ObservatoryState, TruthProvenance};

#[component]
pub fn ExecutionInspector(
    state: RwSignal<ObservatoryState>,
    selected: RwSignal<Option<String>>,
    open_transcript: Callback<String>,
) -> impl IntoView {
    view! {
        <Show when=move || selected.get().is_some()>
            <aside class="ocean-floor__inspector" aria-label="Selected execution inspector">
                {move || {
                    let Some(execution_id) = selected.get() else {
                        return ().into_any();
                    };
                    let current = state.get();
                    let Some(node) = current.nodes.get(&execution_id).cloned() else {
                        return ().into_any();
                    };
                    let session_id = node.session_id.clone();
                    let transcript_session = session_id.clone();
                    view! {
                        <div class="ocean-floor__inspector-head">
                            <div>
                                <span class="ocean-floor__inspector-kicker">"Execution station"</span>
                                <h2>{node.label()}</h2>
                            </div>
                            <button
                                class="ocean-floor__icon-button"
                                type="button"
                                aria-label="close inspector"
                                on:click=move |_| selected.set(None)
                            >"✕"</button>
                        </div>
                        <div class="ocean-floor__status-line">
                            <span class=format!("ocean-floor__phase is-{}", node.phase.label().replace(' ', "-"))>
                                {node.phase.label()}
                            </span>
                            <span>{truth_label(node.truth)}</span>
                        </div>
                        <dl class="ocean-floor__facts">
                            <div><dt>"Execution"</dt><dd>{short_id(&node.execution_id)}</dd></div>
                            <div><dt>"Root"</dt><dd>{short_id(&node.root_execution_id)}</dd></div>
                            <div><dt>"Session"</dt><dd>{if session_id.is_empty() { "not projected".into() } else { short_id(&session_id) }}</dd></div>
                            <div><dt>"Cursor"</dt><dd>{node.last_cursor}</dd></div>
                            <div><dt>"Model"</dt><dd>{node.model_alias.clone().unwrap_or_else(|| "not projected".into())}</dd></div>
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
                                    <ul>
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
    fn format_duration_renders_milliseconds_below_one_second() {
        assert_eq!(format_duration(0), "0 ms");
        assert_eq!(format_duration(999), "999 ms");
    }

    #[test]
    fn format_duration_renders_seconds_at_or_above_one_second() {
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
