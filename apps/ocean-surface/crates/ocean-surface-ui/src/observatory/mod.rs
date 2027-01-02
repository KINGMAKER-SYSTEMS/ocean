pub mod activity_pills;
pub mod adapter;
pub mod connection_announcement;
pub mod domain;
pub mod floor_body;
pub mod inspector;
pub mod layout;
pub mod reducer;
pub mod replay;
pub mod scene;
pub mod semantic_list;
pub mod shelf;

use leptos::prelude::*;

use crate::daemon::Daemon;
use adapter::ObservatoryClient;
use connection_announcement::ConnectionAnnouncement;
use domain::IntegrityState;
use floor_body::{
    connection_details, daemon_health_url, empty_floor, floor_body, replay_disabled, FloorBody,
    CHECK_DAEMON_STATUS, DEGRADED_BANNER, REQUEST_FRESH_SNAPSHOT, UNABLE_TO_CONNECT,
};
use inspector::ExecutionInspector;
use scene::FloorScene;
use semantic_list::SemanticExecutionList;
use shelf::{attention_shelf, dismiss_attention, AttentionShelf, ShelfAnnouncements};

#[component]
pub fn OceanFloor(daemon: Daemon, open: RwSignal<bool>) -> impl IntoView {
    let client = ObservatoryClient::new();
    let shelf = {
        let compact = shelf::compact_mode();
        Memo::new(move |_| {
            client.state.with(|state| {
                if compact.get() {
                    shelf::compact_attention_shelf(&state.attention)
                } else {
                    attention_shelf(&state.attention)
                }
            })
        })
    };
    let selected = RwSignal::new(None::<String>);
    let semantic_view = RwSignal::new(forced_colors_active());
    let replay = RwSignal::new(false);
    let replay_max = RwSignal::new(0_u64);
    let initial_zoom = initial_floor_zoom();
    let zoom = RwSignal::new(initial_zoom);
    let base_url = daemon.url;

    client.connect(base_url);
    on_cleanup(move || client.stop());

    Effect::new(move |_| {
        let state = client.state.get();
        if !replay.get() {
            replay_max.set(state.cursor);
        }
        if selected
            .get()
            .as_ref()
            .is_some_and(|id| !state.nodes.contains_key(id))
        {
            selected.set(None);
        }
    });

    // Refresh from a replayed past resumes the live stream; a snapshot alone
    // would relabel the paused view as live without tailing new events.
    let refresh_or_resume = move || {
        if replay.get_untracked() {
            replay.set(false);
            client.connect(base_url);
        } else {
            client.refresh(base_url);
        }
    };

    let daemon_for_transcript = daemon.clone();
    let open_transcript = Callback::new(move |session_id: String| {
        if session_id.is_empty() {
            return;
        }
        daemon_for_transcript.switch_session(session_id, "Observed session".into());
        open.set(false);
    });

    view! {
        <section class="ocean-floor" role="dialog" aria-modal="true" aria-label="Ocean Floor observatory">
            <header class="ocean-floor__header">
                <div class="ocean-floor__identity">
                    <crate::icons::WaveBadge spinning=false compact=true />
                    <div>
                        <strong>"Ocean Floor"</strong>
                        <span>"observatory · durable real events"</span>
                    </div>
                </div>
                <div class="ocean-floor__telemetry">
                    <span class=move || format!("ocean-floor__connection is-{}", client.connection.get().label())>
                        <span class="ocean-floor__connection-dot"></span>
                        {move || client.connection.get().label()}
                    </span>
                    <span>{move || {
                        let state = client.state.get();
                        format!("{} active · {} running", state.active_count(), state.running_count())
                    }}</span>
                    <span>{move || format!("cursor {}", client.state.get().cursor)}</span>
                    <ConnectionAnnouncement connection=client.connection />
                </div>
                <div class="ocean-floor__header-actions">
                    <div class="ocean-floor__view-switch" role="group" aria-label="Observatory view">
                        <button
                            type="button"
                            class:active=move || !semantic_view.get()
                            aria-pressed=move || (!semantic_view.get()).to_string()
                            on:click=move |_| semantic_view.set(false)
                        >"Floor"</button>
                        <button
                            type="button"
                            class:active=move || semantic_view.get()
                            aria-pressed=move || semantic_view.get().to_string()
                            on:click=move |_| semantic_view.set(true)
                        >"List"</button>
                    </div>
                    <button
                        class="ocean-floor__icon-button"
                        type="button"
                        aria-label="close Ocean Floor"
                        on:click=move |_| open.set(false)
                    >"✕"</button>
                </div>
            </header>

            <Show
                when=move || floor_body(client.state.get().integrity) == FloorBody::Normal
                fallback=move || view! {
                    <div class="ocean-floor__unreachable" role="alert">
                        <strong>{UNABLE_TO_CONNECT}</strong>
                        <p>{move || connection_details(client.state.get().last_error.as_deref())}</p>
                        <button type="button" on:click=move |_| refresh_or_resume()>"Retry"</button>
                        <a href=move || daemon_health_url(&base_url.get())>{CHECK_DAEMON_STATUS}</a>
                    </div>
                }
            >
            <section class="ocean-floor__attention" aria-label="Needs attention">
                <strong>"Needs attention"</strong>
                <ShelfAnnouncements state=client.state shelf=shelf />
                <div class="ocean-floor__attention-items">
                    <Show
                        when=move || shelf.with(shelf_body) == ShelfBody::EmptyRow
                        fallback=move || view! {
                            <For
                                each=move || shelf.with(|shelf| shelf.visible.clone())
                                key=|item| format!("{}:{}", item.execution_id, item.reason)
                                children=move |item| {
                                    let execution_id = item.execution_id.clone();
                                    let dismiss_id = item.execution_id.clone();
                                    let dismiss_reason = item.reason.clone();
                                    let dismiss_label = format!("Dismiss {}", item.reason.replace('_', " "));
                                    view! {
                                        <span class="ocean-floor__attention-entry">
                                            <button
                                                type="button"
                                                class=format!("ocean-floor__attention-item is-{}", item.priority.label())
                                                on:click=move |_| selected.set(Some(execution_id.clone()))
                                            >
                                                <span class="ocean-floor__priority-shape" aria-hidden="true"></span>
                                                <span>{item.reason.replace('_', " ")}</span>
                                            </button>
                                            <button
                                                type="button"
                                                class="ocean-floor__attention-dismiss"
                                                aria-label=dismiss_label
                                                on:click=move |_| {
                                                    client.state.update(|state| {
                                                        dismiss_attention(
                                                            &mut state.attention,
                                                            &dismiss_id,
                                                            &dismiss_reason,
                                                        );
                                                    });
                                                }
                                            >"✕"</button>
                                        </span>
                                    }
                                }
                            />
                            <Show when=move || shelf.with(|shelf| shelf.hidden > 0)>
                                <span class="ocean-floor__attention-more">
                                    {move || shelf.with(AttentionShelf::more_label)}
                                </span>
                            </Show>
                        }
                    >
                        <p class="ocean-floor__attention-empty">{shelf::EMPTY_SHELF_TEXT}</p>
                    </Show>
                </div>
            </section>

            <Show when=move || client.state.get().integrity != IntegrityState::Live>
                <div class="ocean-floor__integrity" role="status">
                    <strong>{DEGRADED_BANNER}</strong>
                    <span>{move || {
                        let state = client.state.get();
                        format!(
                            "{} · {}",
                            state.integrity.label(),
                            state.last_error.unwrap_or_else(|| "Requesting a fresh snapshot.".into())
                        )
                    }}</span>
                    <button type="button" on:click=move |_| refresh_or_resume()>{REQUEST_FRESH_SNAPSHOT}</button>
                </div>
            </Show>

            <main class="ocean-floor__main" class:has-inspector=move || selected.get().is_some()>
                <Show
                    when=move || !semantic_view.get()
                    fallback=move || view! {
                        <SemanticExecutionList state=client.state selected=selected />
                    }
                >
                    <div class="ocean-floor__scene-shell">
                        <div class="ocean-floor__scene-tools" role="group" aria-label="Floor zoom">
                            <button
                                type="button"
                                aria-label="zoom out"
                                on:click=move |_| zoom.update(|value| *value = next_zoom(*value, false))
                            >"−"</button>
                            <span>{move || format!("{:.0}%", zoom.get() * 100.0)}</span>
                            <button
                                type="button"
                                aria-label="zoom in"
                                on:click=move |_| zoom.update(|value| *value = next_zoom(*value, true))
                            >"+"</button>
                            <button type="button" on:click=move |_| zoom.set(initial_zoom)>"Reset"</button>
                        </div>
                        <FloorScene state=client.state selected=selected zoom=zoom />
                    </div>
                </Show>
                <ExecutionInspector
                    state=client.state
                    selected=selected
                    open_transcript=open_transcript
                />
            </main>

            <footer class="ocean-floor__replay" aria-label="Replay controls">
                <button
                    type="button"
                    class:active=move || !replay.get()
                    disabled=move || replay_disabled(client.state.get().integrity, !client.state.get().nodes.is_empty())
                    on:click=move |_| {
                        replay.set(false);
                        client.connect(base_url);
                    }
                >"● Live"</button>
                <span>"Replay"</span>
                <input
                    type="range"
                    aria-label="Replay cursor"
                    disabled=move || replay_disabled(client.state.get().integrity, !client.state.get().nodes.is_empty())
                    min=move || client.state.get().earliest_cursor.to_string()
                    max=move || replay_max.get().max(client.state.get().cursor).to_string()
                    prop:value=move || client.state.get().cursor.to_string()
                    on:change=move |event| {
                        let value = event_target_value(&event).parse::<u64>().unwrap_or_default();
                        replay.set(true);
                        client.stop();
                        client.replay_to(base_url, value);
                    }
                />
                <output>{move || client.state.get().cursor}</output>
                <button type="button" on:click=move |_| refresh_or_resume()>"Refresh"</button>
                <Show when=move || empty_floor(!client.state.get().nodes.is_empty(), client.loading.get())>
                    <a href=daemon_health_url(&base_url.get())>"Check daemon health"</a>
                </Show>
            </footer>
            </Show>

            <Show when=move || client.loading.get() && client.state.get().nodes.is_empty()>
                <div class="ocean-floor__loading" role="status">
                    <crate::icons::WaveBadge spinning=true compact=false />
                    <span>"Reading the durable floor…"</span>
                </div>
            </Show>
        </section>
    }
}

/// Which body the attention shelf shows (reducer contract §4.3/§7.1): the
/// empty-state row, or the at most ten visible items with their dismiss
/// controls and `+N more` aggregate. The `<Show>` in [`OceanFloor`] renders
/// [`ShelfBody::EmptyRow`] as its children and the item list as its fallback,
/// so the empty row appears only when no item needs attention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShelfBody {
    EmptyRow,
    Items,
}

fn shelf_body(shelf: &AttentionShelf) -> ShelfBody {
    if shelf.is_empty() {
        ShelfBody::EmptyRow
    } else {
        ShelfBody::Items
    }
}

fn initial_floor_zoom() -> f64 {
    let width = web_sys::window()
        .and_then(|window| window.inner_width().ok())
        .and_then(|value| value.as_f64())
        .unwrap_or(1_024.0);
    if width < 500.0 {
        0.5
    } else if width < 900.0 {
        0.75
    } else {
        1.0
    }
}

const ZOOM_LEVELS: [f64; 5] = [0.5, 0.75, 1.0, 1.5, 2.0];

fn next_zoom(current: f64, increase: bool) -> f64 {
    if increase {
        ZOOM_LEVELS
            .into_iter()
            .find(|level| *level > current)
            .unwrap_or(2.0)
    } else {
        ZOOM_LEVELS
            .into_iter()
            .rev()
            .find(|level| *level < current)
            .unwrap_or(0.5)
    }
}

fn forced_colors_active() -> bool {
    web_sys::window()
        .and_then(|window| window.match_media("(forced-colors: active)").ok())
        .flatten()
        .map(|query| query.matches())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::domain::{
        AttentionItem, AttentionPriority, ExecutionPhase, ExecutionState, ObservatoryState,
        TruthProvenance,
    };
    use super::next_zoom;
    use super::shelf::attention_shelf;
    use super::{shelf_body, ShelfBody};

    fn attention_item(id: &str) -> AttentionItem {
        AttentionItem {
            execution_id: id.into(),
            priority: AttentionPriority::High,
            reason: "permission_waiting".into(),
            occurred_at: "2026-12-31T00:00:00Z".into(),
            dismissed: false,
            interrupted: false,
        }
    }

    #[test]
    fn attention_items_list_instead_of_the_empty_row() {
        let shelf = attention_shelf(&[attention_item("exec-1")]);
        assert_eq!(shelf_body(&shelf), ShelfBody::Items);
    }

    #[test]
    fn an_empty_shelf_shows_the_empty_row() {
        assert_eq!(shelf_body(&attention_shelf(&[])), ShelfBody::EmptyRow);
    }

    #[test]
    fn dismissing_the_only_item_returns_the_empty_row() {
        let mut only = attention_item("exec-1");
        only.dismissed = true;
        assert_eq!(shelf_body(&attention_shelf(&[only])), ShelfBody::EmptyRow);
    }

    #[test]
    fn active_counts_are_truthful_and_terminal_aware() {
        let mut state = ObservatoryState::default();
        for (id, phase) in [
            ("running", ExecutionPhase::Running),
            ("done", ExecutionPhase::Finished),
        ] {
            state.nodes.insert(
                id.into(),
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
                    started_at: "2026-07-17T00:00:00Z".into(),
                    last_cursor: 1,
                    duration_millis: None,
                },
            );
        }
        assert_eq!(state.active_count(), 1);
        assert_eq!(state.running_count(), 1);
    }

    #[test]
    fn next_zoom_increases_through_every_level() {
        assert_eq!(next_zoom(0.5, true), 0.75);
        assert_eq!(next_zoom(0.75, true), 1.0);
        assert_eq!(next_zoom(1.0, true), 1.5);
        assert_eq!(next_zoom(1.5, true), 2.0);
    }

    #[test]
    fn next_zoom_decreases_through_every_level() {
        assert_eq!(next_zoom(2.0, false), 1.5);
        assert_eq!(next_zoom(1.5, false), 1.0);
        assert_eq!(next_zoom(1.0, false), 0.75);
        assert_eq!(next_zoom(0.75, false), 0.5);
    }

    #[test]
    fn next_zoom_clamps_at_both_ends() {
        assert_eq!(next_zoom(2.0, true), 2.0);
        assert_eq!(next_zoom(0.5, false), 0.5);
    }

    #[test]
    fn next_zoom_snaps_off_grid_values_to_neighbouring_levels() {
        assert_eq!(next_zoom(1.2, true), 1.5);
        assert_eq!(next_zoom(1.2, false), 1.0);
    }
}
