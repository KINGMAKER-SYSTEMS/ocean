//! Reading a long transcript back. Sessions and rooms open on their newest
//! rows; the ones before them load a page at a time as the reader comes near.

use leptos::html;
use leptos::prelude::*;

/// What comes before the oldest loaded row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum OlderRows {
    /// Nothing: the loaded rows begin with the first one.
    #[default]
    None,
    /// Rows that are not loaded.
    Unread,
    /// Rows whose newest page is on its way.
    Loading,
    /// Rows whose newest page did not arrive.
    Failed,
}

impl OlderRows {
    pub(crate) fn remain(some: bool) -> Self {
        if some {
            Self::Unread
        } else {
            Self::None
        }
    }

    /// Take the next page to load. False when there is none, or while one is on
    /// its way.
    pub(crate) fn claim(older: RwSignal<Self>) -> bool {
        let free = matches!(older.get_untracked(), Self::Unread | Self::Failed);
        if free {
            older.set(Self::Loading);
        }
        free
    }
}

/// To call right before a page of older rows is put in front of the loaded ones.
pub(crate) type BeforeInsert = Box<dyn FnOnce()>;

/// Loads older rows into a scrolling transcript and holds the reader's place.
#[derive(Clone, Copy)]
pub(crate) struct ReadBack {
    older: RwSignal<OlderRows>,
    transcript: NodeRef<html::Div>,
    /// Whether the view follows the newest row.
    follows: RwSignal<bool>,
    load: StoredValue<Box<dyn Fn(BeforeInsert)>, LocalStorage>,
}

impl ReadBack {
    /// `load` puts the next page in front of the loaded rows and leaves how that
    /// went in `older`.
    pub(crate) fn new(
        older: RwSignal<OlderRows>,
        transcript: NodeRef<html::Div>,
        follows: RwSignal<bool>,
        load: impl Fn(BeforeInsert) + 'static,
    ) -> Self {
        let read_back = Self {
            older,
            transcript,
            follows,
            load: StoredValue::new_local(Box::new(load)),
        };
        // A page can leave the reader near the top still: not every row of it
        // has to show.
        Effect::new(move |_| {
            if older.get() == OlderRows::Unread {
                request_animation_frame(move || read_back.if_near_top());
            }
        });
        read_back
    }

    /// Load the next page if the reader is about to need it. For every scroll.
    pub(crate) fn if_near_top(self) {
        if self.older.get_untracked() != OlderRows::Unread {
            return;
        }
        // The view may be gone by the time a frame runs.
        let Some(Some(el)) = self.transcript.try_get_untracked() else {
            return;
        };
        if is_near_top(
            el.scroll_height(),
            el.scroll_top(),
            el.client_height(),
            self.follows.get_untracked(),
        ) {
            self.load();
        }
    }

    fn load(self) {
        let Some(el) = self.transcript.get_untracked() else {
            return;
        };
        // The rows land above the ones the reader is looking at. Measured from
        // the end, their place does not change.
        let hold_place = move || {
            let from_end = el.scroll_height() - el.scroll_top();
            request_animation_frame(move || el.set_scroll_top(el.scroll_height() - from_end));
        };
        self.load.with_value(|load| load(Box::new(hold_place)));
    }

    /// The top row of the transcript while older ones remain. It says that they
    /// do, and it is the way to them without a scroll or after a failure.
    pub(crate) fn button(self) -> impl IntoView {
        let remain = Memo::new(move |_| self.older.get() != OlderRows::None);
        move || {
            remain.get().then(|| {
                view! {
                    <button
                        class="transcript-older"
                        type="button"
                        disabled=move || self.older.get() == OlderRows::Loading
                        on:click=move |_| self.load()
                    >
                        {move || match self.older.get() {
                            OlderRows::Loading => "Loading older messages\u{2026}",
                            OlderRows::Failed => "Older messages did not load. Try again",
                            OlderRows::Unread | OlderRows::None => "Load older messages",
                        }}
                    </button>
                }
            })
        }
    }
}

/// Whether the reader is within a screen of the oldest loaded row. One who
/// follows the newest row counts as being there even before the frame that
/// scrolls to it.
fn is_near_top(scroll_height: i32, scroll_top: i32, client_height: i32, follows: bool) -> bool {
    let above = if follows {
        scroll_height - client_height
    } else {
        scroll_top
    };
    client_height > 0 && above < client_height
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_rows_are_due_within_a_screen_of_the_oldest_loaded_row() {
        // Reading in the middle, then near the top.
        assert!(!is_near_top(3_000, 1_200, 500, false));
        assert!(is_near_top(3_000, 499, 500, false));
        assert!(is_near_top(3_000, 0, 500, false));
        // A fresh fill still sits at the top until the frame that pins it to
        // its newest row, so nothing older is due.
        assert!(!is_near_top(3_000, 0, 500, true));
        // Unless it is short.
        assert!(is_near_top(800, 300, 500, true));
        assert!(is_near_top(500, 0, 500, true));
        // Not laid out yet.
        assert!(!is_near_top(0, 0, 0, true));
    }

    #[test]
    fn one_page_is_loaded_at_a_time() {
        let older = RwSignal::new(OlderRows::remain(true));
        assert!(OlderRows::claim(older));
        assert!(!OlderRows::claim(older), "it is on its way");
        older.set(OlderRows::Failed);
        assert!(OlderRows::claim(older));
        older.set(OlderRows::remain(false));
        assert!(!OlderRows::claim(older));
        assert_eq!(older.get_untracked(), OlderRows::None);
    }
}
