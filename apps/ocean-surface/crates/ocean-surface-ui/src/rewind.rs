//! `/rewind`: pick a turn of the open chat, see what taking it back does to the project,
//! and take it back. The daemon makes the plan and carries out exactly that one
//! (`ocean-agent-sdk/src/undo.rs`); this dialog only shows its words, as the one of the
//! terminal does. The door for connected devices lets none of this through.

use chrono::DateTime;
use gloo_net::http::{Request, RequestBuilder};
use leptos::prelude::*;
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};
use wasm_bindgen_futures::spawn_local;

use crate::components::hold_focus;
use crate::room_messages::viewer_time;

const NOTHING: &str = "No turn of this chat changed a file.";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Changes {
    /// Why nothing is recorded in the folder of the chat.
    #[serde(default)]
    off: Option<String>,
    /// The newest first.
    turns: Vec<Turn>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Turn {
    turn_id: String,
    started_ms: i64,
    prompt: String,
    files: Vec<Value>,
    /// It is an undo itself.
    #[serde(default)]
    undoes: Vec<String>,
    #[serde(default)]
    taken_back: bool,
    #[serde(default)]
    not_recorded: Option<String>,
}

impl Turn {
    fn title(&self) -> String {
        match self.undoes.is_empty() {
            true => self.prompt.clone(),
            false => format!("Undo of {}", self.prompt),
        }
    }

    fn detail(&self) -> String {
        let at = DateTime::from_timestamp_millis(self.started_ms).unwrap_or_default();
        let at = viewer_time(&at.to_rfc3339()).unwrap_or_default();
        let state = match &self.not_recorded {
            _ if self.taken_back => "taken back".into(),
            Some(why) if self.files.is_empty() => format!("not recorded: {why}"),
            _ => files(self.files.len()),
        };
        format!("{} \u{00B7} {state}", at.format("%b %-d %H:%M"))
    }
}

/// What an undo will write, or has written.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Plan {
    turns: Vec<String>,
    files: Vec<PlannedFile>,
    left_alone: Vec<LeftAlone>,
    stays: Vec<String>,
    digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct PlannedFile {
    path: String,
    action: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct LeftAlone {
    path: String,
    reason: String,
}

impl Plan {
    /// One line for each file that comes back.
    fn lines(&self) -> Vec<String> {
        let line = |file: &PlannedFile| {
            let does = match file.action.as_str() {
                "restore" => "Restore",
                "merge" => "Restore, but keep later edits of",
                "delete" => "Delete",
                other => other,
            };
            format!("{does} {}", file.path)
        };
        self.files.iter().map(line).collect()
    }

    /// Whatever does not come back.
    fn rest(&self) -> Vec<String> {
        let left = self.left_alone.iter();
        let left = left.map(|file| format!("{}: {}", file.path, file.reason));
        left.chain(self.stays.iter().cloned()).collect()
    }

    fn done(&self) -> String {
        let left = match self.left_alone.len() {
            0 => String::new(),
            many => format!(", {many} left alone"),
        };
        format!("Took back {}{left}.", files(self.files.len()))
    }
}

fn files(count: usize) -> String {
    match count {
        1 => "1 file".into(),
        many => format!("{many} files"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Wait(&'static str),
    Pick(Changes),
    Confirm {
        title: String,
        plan: Plan,
    },
    /// The last word: what was done, or why nothing was.
    Said {
        words: String,
        is_error: bool,
    },
}

#[derive(Clone, Copy)]
pub struct RewindState {
    base: RwSignal<String>,
    /// The chat that is taken back. None while the dialog is closed.
    chat: RwSignal<Option<String>>,
    step: RwSignal<Step>,
    /// The newest request. An answer to an older one, or to a dialog that was closed,
    /// is dropped.
    request: RwSignal<u64>,
}

impl RewindState {
    pub fn new(base: RwSignal<String>) -> Self {
        Self {
            base,
            chat: RwSignal::new(None),
            step: RwSignal::new(Step::Wait("")),
            request: RwSignal::new(0),
        }
    }

    /// Open the dialog for this chat.
    pub fn show(self, chat: Option<String>) {
        self.chat.set(Some(chat.clone().unwrap_or_default()));
        if chat.is_none() {
            return self.step.set(said_nothing());
        }
        self.list();
    }

    fn close(self) {
        self.request.update(|number| *number += 1);
        self.chat.set(None);
    }

    fn list(self) {
        let request = Request::get(&self.url("changes"));
        self.ask(
            "Reading what the turns changed\u{2026}",
            request,
            None,
            Step::Pick,
        );
    }

    fn plan(self, turn: Turn) {
        let title = turn.title();
        let body = json!({ "turns": [turn.turn_id] });
        let request = Request::post(&self.url("undo"));
        let next = move |plan| Step::Confirm { title, plan };
        self.ask("Looking at the project\u{2026}", request, Some(body), next);
    }

    fn take_back(self, plan: Plan) {
        let body = json!({ "turns": plan.turns, "digest": plan.digest });
        let request = Request::post(&self.url("undo"));
        let next = |done: Plan| Step::Said {
            words: format!("{} /rewind can undo this too.", done.done()),
            is_error: false,
        };
        self.ask("Taking it back\u{2026}", request, Some(body), next);
    }

    fn url(self, what: &str) -> String {
        let base = self.base.get_untracked();
        let chat = self.chat.get_untracked().unwrap_or_default();
        format!("{}/v1/sessions/{chat}/{what}", base.trim_end_matches('/'))
    }

    fn ask<T: DeserializeOwned>(
        self,
        meanwhile: &'static str,
        request: RequestBuilder,
        body: Option<Value>,
        next: impl FnOnce(T) -> Step + 'static,
    ) {
        self.step.set(Step::Wait(meanwhile));
        let number = self.request.get_untracked() + 1;
        self.request.set(number);
        spawn_local(async move {
            let step = match answer(request, body).await {
                Ok(answer) => next(answer),
                Err(words) => Step::Said {
                    words,
                    is_error: true,
                },
            };
            if self.request.get_untracked() == number {
                self.step.set(step);
            }
        });
    }
}

fn said_nothing() -> Step {
    Step::Said {
        words: NOTHING.into(),
        is_error: false,
    }
}

async fn answer<T: DeserializeOwned>(
    request: RequestBuilder,
    body: Option<Value>,
) -> Result<T, String> {
    let sent = match body {
        Some(body) => match request.json(&body) {
            Ok(request) => request.send().await,
            Err(error) => Err(error),
        },
        None => request.send().await,
    };
    let answer = sent.map_err(|_| "Couldn't reach Ocean. Check your connection.")?;
    let status = answer.status();
    read(status, &answer.text().await.unwrap_or_default())
}

fn read<T: DeserializeOwned>(status: u16, body: &str) -> Result<T, String> {
    if status == 401 {
        return Err("Your Ocean session has ended. Reload the page and sign in again.".into());
    }
    let answer: Value = serde_json::from_str(body).unwrap_or_default();
    if status != 200 {
        // The daemon's own sentence.
        let why = answer["error"].as_str().map(str::to_string);
        return Err(why.unwrap_or_else(|| format!("Ocean could not do this ({status}).")));
    }
    serde_json::from_value(answer).map_err(|_| "Ocean's answer could not be read.".into())
}

#[component]
pub fn RewindDialog(state: RewindState) -> impl IntoView {
    view! {
        <Show when=move || state.chat.with(Option::is_some)>
            <Rewind state=state />
        </Show>
    }
}

#[component]
fn Rewind(state: RewindState) -> impl IntoView {
    let panel: NodeRef<leptos::html::Div> = NodeRef::new();
    Effect::new(move |_| {
        if let Some(element) = panel.get() {
            let _ = element.focus();
        }
    });
    hold_focus(panel, move || {
        state.step.track();
        true
    });
    view! {
        <div class="coding-plans-overlay" on:click=move |_| state.close()>
            <div
                class="coding-plans"
                node_ref=panel
                role="dialog"
                aria-modal="true"
                aria-labelledby="rewind-title"
                tabindex="-1"
                on:click=|event| event.stop_propagation()
                on:keydown=move |event| {
                    if event.key() == "Escape" {
                        event.stop_propagation();
                        state.close();
                    }
                }
            >
                <header class="coding-plans__head">
                    <h2 class="coding-plans__title" id="rewind-title">"Take back a turn"</h2>
                    <button
                        class="sessions-panel__close"
                        type="button"
                        aria-label="Close"
                        on:click=move |_| state.close()
                    >
                        "✕"
                    </button>
                </header>
                {move || match state.step.get() {
                    Step::Wait(meanwhile) => {
                        view! { <p class="coding-plans__note" role="status">{meanwhile}</p> }.into_any()
                    }
                    Step::Pick(changes) => view! { <Turns state=state changes=changes /> }.into_any(),
                    Step::Confirm { title, plan } => {
                        view! { <Confirm state=state title=title plan=plan /> }.into_any()
                    }
                    Step::Said { words, is_error: false } => {
                        view! { <p class="coding-plans__note" role="status">{words}</p> }.into_any()
                    }
                    // The project may have changed, so a plan is no longer good.
                    Step::Said { words, .. } => {
                        view! {
                            <p class="coding-plans__error" role="alert">{words}</p>
                            <div class="coding-plans__actions">
                                <button
                                    class="swipedeck-btn"
                                    type="button"
                                    on:click=move |_| state.list()
                                >
                                    "Look again"
                                </button>
                            </div>
                        }
                            .into_any()
                    }
                }}
            </div>
        </div>
    }
}

#[component]
fn Turns(state: RewindState, changes: Changes) -> impl IntoView {
    let off = changes
        .off
        .map(|why| format!("Ocean does not record changes here: {why}."));
    let is_empty = changes.turns.is_empty() && off.is_none();
    let turns = changes.turns.into_iter().map(|turn| {
        let (title, detail) = (turn.title(), turn.detail());
        let turn = StoredValue::new(turn);
        view! {
            <li class="coding-plans__row">
                <div class="coding-plans__summary">
                    <span class="coding-plans__name">{title}</span>
                    <span class="coding-plans__detail">{detail}</span>
                    <span class="coding-plans__status">
                        <button
                            class="swipedeck-btn"
                            type="button"
                            on:click=move |_| state.plan(turn.get_value())
                        >
                            "Look"
                        </button>
                    </span>
                </div>
            </li>
        }
    });
    view! {
        {off.map(|off| view! { <p class="coding-plans__note">{off}</p> })}
        {is_empty.then(|| view! { <p class="coding-plans__note">{NOTHING}</p> })}
        <ul class="coding-plans__list">{turns.collect_view()}</ul>
    }
}

#[component]
fn Confirm(state: RewindState, title: String, plan: Plan) -> impl IntoView {
    let (lines, rest) = (plan.lines(), plan.rest());
    let has_files = !lines.is_empty();
    let plan = StoredValue::new(plan);
    let list = |lines: Vec<String>| {
        let lines = lines
            .into_iter()
            .map(|line| view! { <li class="coding-plans__note">{line}</li> });
        view! { <ul class="coding-plans__list">{lines.collect_view()}</ul> }
    };
    view! {
        <p class="coding-plans__name">{title}</p>
        {if has_files {
            list(lines).into_any()
        } else {
            view! { <p class="coding-plans__note">"There is nothing to take back."</p> }.into_any()
        }}
        {(!rest.is_empty())
            .then(|| view! { <p class="coding-plans__name">"Does not come back"</p> {list(rest)} })}
        <div class="coding-plans__actions">
            <button class="swipedeck-btn" type="button" on:click=move |_| state.list()>
                "Back"
            </button>
            {has_files
                .then(|| {
                    view! {
                        <button
                            class="swipedeck-btn swipedeck-btn--danger"
                            type="button"
                            on:click=move |_| state.take_back(plan.get_value())
                        >
                            "Take back"
                        </button>
                    }
                })}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_turn_says_what_it_changed() {
        let turn = |extra: Value| {
            let mut turn = json!({
                "turn_id": "t1", "started_ms": 1_798_106_520_000_i64, "prompt": "Fix the tests",
                "files": [{ "path": "a.rs", "change": "changed" }],
            });
            let fields = turn.as_object_mut().unwrap();
            fields.extend(extra.as_object().unwrap().clone());
            turn
        };
        let answer = json!({ "ok": true, "turns": [
            turn(json!({})),
            turn(json!({ "undoes": ["t0"], "files": [{}, {}] })),
            turn(json!({ "taken_back": true })),
            turn(json!({ "files": [], "not_recorded": "too large" })),
        ] });
        let changes: Changes = read(200, &answer.to_string()).unwrap();
        let shown: Vec<_> = changes
            .turns
            .iter()
            .map(|turn| (turn.title(), turn.detail()))
            .collect();
        let row = |title: &str, state: &str| {
            (title.to_string(), format!("Dec 24 10:02 \u{00B7} {state}"))
        };
        assert_eq!(
            shown,
            [
                row("Fix the tests", "1 file"),
                row("Undo of Fix the tests", "2 files"),
                row("Fix the tests", "taken back"),
                row("Fix the tests", "not recorded: too large"),
            ]
        );
    }

    #[test]
    fn a_plan_names_what_comes_back_and_what_does_not() {
        let answer = json!({
            "ok": true, "turns": ["t1"], "folder": "/w", "digest": "d1",
            "files": [
                { "path": "a.rs", "action": "restore" },
                { "path": "b.rs", "action": "merge" },
                { "path": "c.rs", "action": "delete" },
            ],
            "left_alone": [{ "path": "target/", "reason": "ignored by Git" }],
            "stays": ["Commands that ran are not undone."],
        });
        let plan: Plan = read(200, &answer.to_string()).unwrap();
        assert_eq!(
            plan.lines(),
            [
                "Restore a.rs",
                "Restore, but keep later edits of b.rs",
                "Delete c.rs"
            ]
        );
        assert_eq!(
            plan.rest(),
            [
                "target/: ignored by Git",
                "Commands that ran are not undone."
            ]
        );
        assert_eq!(plan.done(), "Took back 3 files, 1 left alone.");
    }

    #[test]
    fn a_refusal_is_the_daemons_sentence() {
        let busy = "this chat is still working; stop it or wait until it is done";
        let refused = json!({ "ok": false, "error": busy }).to_string();
        assert_eq!(read::<Plan>(409, &refused), Err(busy.into()));
        let words = read::<Plan>(502, "daemon unreachable").unwrap_err();
        assert_eq!(words, "Ocean could not do this (502).");
        assert!(read::<Plan>(401, "").unwrap_err().contains("sign in again"));
        assert!(read::<Plan>(200, "{}").is_err());
    }

    /// Nothing but the digest of a plan that was on the screen writes to the project.
    #[test]
    fn a_closed_dialog_takes_no_answer() {
        let state = RewindState::new(RwSignal::new("http://ocean/".into()));
        state.show(None);
        assert_eq!(state.step.get_untracked(), said_nothing());
        state.chat.set(Some("c1".into()));
        assert_eq!(state.url("undo"), "http://ocean/v1/sessions/c1/undo");
        let before = state.request.get_untracked();
        state.close();
        assert_ne!(state.request.get_untracked(), before);
        assert_eq!(state.chat.get_untracked(), None);
    }
}
