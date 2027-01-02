//! Empty inspector state (reducer contract §6.2): nothing is selected, or the
//! selected execution is no longer in `state.nodes` (evicted by the tracked cap
//! or dropped by a snapshot).

use leptos::prelude::*;

pub(super) const EMPTY_INSPECTOR_TEXT: &str =
    "Select an execution from the list to inspect its details.";

fn close(selected: RwSignal<Option<String>>) {
    selected.set(None);
}

/// The §6.2 text alone: nothing is selected, so there is nothing to close.
pub(super) fn no_selection_inspector() -> impl IntoView {
    view! { <p role="status">{EMPTY_INSPECTOR_TEXT}</p> }
}

/// The §6.2 text with a close button that clears the selection.
pub(super) fn empty_inspector(selected: RwSignal<Option<String>>) -> impl IntoView {
    view! {
        <div class="ocean-floor__inspector-head">
            <button
                class="ocean-floor__icon-button"
                type="button"
                aria-label="close inspector"
                on:click=move |_| close(selected)
            >"✕"</button>
        </div>
        <p role="status">{EMPTY_INSPECTOR_TEXT}</p>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_matches_reducer_contract_6_2() {
        assert_eq!(
            EMPTY_INSPECTOR_TEXT,
            "Select an execution from the list to inspect its details."
        );
    }

    #[test]
    fn close_clears_the_selection() {
        let owner = Owner::new();
        owner.with(|| {
            let selected = RwSignal::new(Some("gone".to_string()));
            close(selected);
            assert_eq!(selected.get_untracked(), None);
        });
    }
}
