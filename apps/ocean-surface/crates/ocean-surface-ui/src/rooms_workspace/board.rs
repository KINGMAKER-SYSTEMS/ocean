//! Read-only view of the daemon's transcript-backed board projection.
use crate::rooms::{encode, Rooms};
use gloo_net::http::Request;
use leptos::prelude::*;
use serde::Deserialize;
use std::collections::BTreeMap;
use wasm_bindgen_futures::spawn_local;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum Clock {
    Confirmed(u64),
    Pending(u64),
}
#[derive(Clone, Debug, Deserialize)]
struct Card {
    id: String,
    title: String,
    column: String,
    assignee: Option<String>,
    closed: bool,
    created_at: Clock,
}
#[derive(Clone, Debug, Deserialize)]
struct Board {
    columns: Vec<String>,
    cards: BTreeMap<String, Card>,
    unsupported_events: u64,
}
#[derive(Deserialize)]
struct Envelope {
    ok: bool,
    board: Board,
}

impl Board {
    fn column(&self, name: &str) -> Vec<Card> {
        let mut cards: Vec<_> = self
            .cards
            .values()
            .filter(|c| !c.closed && c.column == name)
            .cloned()
            .collect();
        cards.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
        cards
    }
}

#[derive(Clone, Copy)]
pub(super) struct BoardState {
    board: RwSignal<Option<Board>>,
    error: RwSignal<bool>,
    loading: RwSignal<bool>,
}
impl BoardState {
    pub fn new(rooms: Rooms, open: RwSignal<bool>) -> Self {
        let state = Self {
            board: RwSignal::new(None),
            error: RwSignal::new(false),
            loading: RwSignal::new(false),
        };
        let generation = RwSignal::new(0_u64);
        Effect::new(move |_| {
            let active = open.get();
            let _origin = rooms.url.get();
            let base = rooms.base();
            let key = rooms.open_key.get();
            // Board events are transcript rows; every new row invalidates the projection.
            let _ = rooms.transcript.get();
            let ticket = generation.get_untracked().wrapping_add(1);
            generation.set(ticket);
            if !active || key.is_none() {
                state.board.set(None);
                state.error.set(false);
                state.loading.set(false);
                return;
            }
            let key = key.unwrap();
            state.loading.set(true);
            state.error.set(false);
            spawn_local(async move {
                let url = format!("{base}/v1/rooms/persistent/{}/board", encode(&key));
                let response = match Request::get(&url).send().await {
                    Ok(r) if r.ok() => r
                        .json::<Envelope>()
                        .await
                        .ok()
                        .filter(|v| v.ok)
                        .map(|v| v.board),
                    _ => None,
                };
                if generation.get_untracked() != ticket
                    || !open.get_untracked()
                    || rooms.base() != base
                    || rooms.open_key.get_untracked().as_deref() != Some(key.as_str())
                {
                    return;
                }
                state.loading.set(false);
                match response {
                    Some(board) => state.board.set(Some(board)),
                    None => {
                        state.board.set(None);
                        state.error.set(true);
                    }
                }
            });
        });
        state
    }
}
#[component]
pub(super) fn BoardPanel(state: BoardState) -> impl IntoView {
    view! {
        <div class="rooms-board" aria-live="polite">
            {move || if state.error.get() { view! { <p class="rooms-board__notice">"Board unavailable"</p> }.into_any() }
                else if let Some(board) = state.board.get() {
                    let unsupported = board.unsupported_events;
                    let sections = board.columns.iter().map(|name| (name.clone(),board.column(name))).collect::<Vec<_>>();
                    view! {
                        {sections.into_iter().map(|(name,cards)| view! {
                            <section class="rooms-board__column">
                                <h4>{name}</h4>
                                <ul>{cards.into_iter().map(|card| view! {
                                    <li class="rooms-board__card"><span>{card.title}</span>{card.assignee.map(|name| view! { <small>{name}</small> })}</li>
                                }).collect_view()}</ul>
                            </section>
                        }).collect_view()}
                        {(unsupported > 0).then(|| view! { <p class="rooms-board__notice">"Some board events are unsupported"</p> })}
                    }.into_any()
                } else if state.loading.get() { view! { <p class="rooms-board__notice">"Loading…"</p> }.into_any() }
                else { ().into_any() }}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn projection_ignores_closed_and_sorts_by_creation() {
        let board: Board = serde_json::from_str(r#"{"columns":["doing"],"cards":{"b":{"id":"b","title":"B","column":"doing","assignee":null,"closed":false,"created_at":{"pending":2}},"a":{"id":"a","title":"A","column":"doing","assignee":"alice","closed":false,"created_at":{"pending":1}},"c":{"id":"c","title":"C","column":"doing","assignee":null,"closed":true,"created_at":{"pending":0}}},"unsupported_events":0}"#).unwrap();
        assert_eq!(
            board
                .column("doing")
                .iter()
                .map(|c| c.title.as_str())
                .collect::<Vec<_>>(),
            vec!["A", "B"]
        );
    }
}
