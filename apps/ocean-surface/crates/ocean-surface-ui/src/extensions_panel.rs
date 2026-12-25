//! The installed extensions of the daemon, to read. They are changed in a
//! terminal on its machine; this panel shows the command and sends no change.
//!
//! What it says about each comes from [`crate::extensions`], which the terminal
//! app uses too.

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::extensions::{
    read_extensions, ListedExtension, CHANGED_IN_TERMINAL, INSTALL_COMMAND, NO_EXTENSIONS,
};

type Answer = Result<Vec<ListedExtension>, String>;

#[derive(Clone, Copy)]
pub struct ExtensionsState {
    open: RwSignal<bool>,
    /// `None` while the daemon has not answered.
    answer: RwSignal<Option<Answer>>,
    base: RwSignal<String>,
    /// The newest request. An answer to an older one is dropped.
    request: RwSignal<u64>,
}

impl ExtensionsState {
    pub fn new(base: RwSignal<String>) -> Self {
        Self {
            open: RwSignal::new(false),
            answer: RwSignal::new(None),
            base,
            request: RwSignal::new(0),
        }
    }

    pub fn show(self) {
        self.open.set(true);
        self.refresh();
    }

    fn close(self) {
        self.open.set(false);
    }

    fn refresh(self) {
        self.answer.set(None);
        let request = self.request.get_untracked() + 1;
        self.request.set(request);
        let base = self.base.get_untracked();
        spawn_local(async move {
            let answer = fetch(&base).await;
            if self.request.get_untracked() == request {
                self.answer.set(Some(answer));
            }
        });
    }
}

async fn fetch(base: &str) -> Answer {
    let url = format!("{}/v1/extensions", base.trim_end_matches('/'));
    let sent = gloo_net::http::Request::get(&url).send().await;
    let response = sent.map_err(|_| "Couldn't reach Ocean. Check your connection.")?;
    let status = response.status();
    let body = response.text().await.map_err(|error| error.to_string())?;
    read(status, &body)
}

fn read(status: u16, body: &str) -> Answer {
    if status == 401 {
        return Err("Your Ocean session has ended. Reload the page and sign in again.".into());
    }
    read_extensions(status, body).map_err(str::to_string)
}

/// One extension as the panel writes it.
#[derive(Debug, PartialEq)]
struct Row {
    title: String,
    detail: String,
    tone: &'static str,
    label: &'static str,
    reason: String,
    next: &'static str,
    command: String,
}

impl From<&ListedExtension> for Row {
    fn from(listed: &ListedExtension) -> Self {
        let view = listed.view();
        let version = listed.extension.version.as_deref();
        Self {
            title: listed.title().to_string(),
            detail: match version {
                Some(version) => format!("{version} \u{00B7} {}", listed.enabled_in()),
                None => listed.enabled_in(),
            },
            tone: match view.state.is_well() {
                Some(true) => "ok",
                Some(false) => "degraded",
                None => "unknown",
            },
            label: view.state.label(),
            reason: view.reason,
            next: view.next,
            command: view.command,
        }
    }
}

#[component]
pub fn ExtensionsPanel(state: ExtensionsState) -> impl IntoView {
    let panel: NodeRef<leptos::html::Div> = NodeRef::new();
    Effect::new(move |_| {
        if state.open.get() {
            if let Some(element) = panel.get() {
                let _ = element.focus();
            }
        }
    });
    view! {
        <div
            class="coding-plans-overlay"
            hidden=move || !state.open.get()
            on:click=move |_| state.close()
        >
            <div
                class="coding-plans"
                node_ref=panel
                role="dialog"
                aria-modal="true"
                aria-labelledby="extensions-title"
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
                    <h2 class="coding-plans__title" id="extensions-title">"Extensions"</h2>
                    <button
                        class="sessions-panel__close"
                        type="button"
                        aria-label="Close extensions"
                        on:click=move |_| state.close()
                    >
                        "✕"
                    </button>
                </header>
                {move || match state.answer.get() {
                    None => {
                        view! { <p class="coding-plans__note" role="status">"Loading\u{2026}"</p> }
                            .into_any()
                    }
                    Some(Err(why)) => {
                        view! {
                            <p class="coding-plans__error" role="alert">{why}</p>
                            <div class="coding-plans__actions">
                                <button
                                    class="swipedeck-btn"
                                    type="button"
                                    on:click=move |_| state.refresh()
                                >
                                    "Try again"
                                </button>
                            </div>
                        }
                            .into_any()
                    }
                    Some(Ok(extensions)) if extensions.is_empty() => {
                        view! {
                            <p class="coding-plans__note">{NO_EXTENSIONS}</p>
                            <code class="extensions__command">{INSTALL_COMMAND}</code>
                        }
                            .into_any()
                    }
                    Some(Ok(extensions)) => {
                        view! {
                            <ul class="coding-plans__list">
                                {extensions
                                    .iter()
                                    .map(|listed| view! { <ExtensionRow row=Row::from(listed) /> })
                                    .collect_view()}
                            </ul>
                        }
                            .into_any()
                    }
                }}
                <p class="coding-plans__note">{CHANGED_IN_TERMINAL}</p>
            </div>
        </div>
    }
}

#[component]
fn ExtensionRow(row: Row) -> impl IntoView {
    view! {
        <li class="coding-plans__row">
            <details class="extensions__item">
                <summary class="coding-plans__summary" data-status=row.tone>
                    <span class="coding-plans__dot" aria-hidden="true"></span>
                    <span class="coding-plans__name">{row.title}</span>
                    <span class="coding-plans__detail">{row.detail}</span>
                    <span class="coding-plans__status" data-status=row.tone>{row.label}</span>
                </summary>
                <p class="coding-plans__note">{row.reason}</p>
                <p class="coding-plans__note">{row.next}":"</p>
                <code class="extensions__command">{row.command}</code>
            </details>
        </li>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    /// What the proxy hands on for a trusted extension with one service.
    fn listed(state: &str, reason: Option<&str>) -> Value {
        json!({
            "extension": {
                "id": "example.a", "name": "Example", "version": "1.2.0",
                "digest": "sha256:ab", "installed": true, "artifact_verified": true,
                "manifest_valid": true, "compatible": true, "trusted": true,
                "global_enabled": false,
                "projects": [{"id": "p-1", "name": "Notes", "enabled": true}],
                "resources": {"services": [{"id": "main"}]},
            },
            "runtime": [{"service_id": "main", "state": state, "reason": reason}],
        })
    }

    fn rows(listed: Vec<Value>) -> Vec<Row> {
        let extensions = read(200, &json!({ "extensions": listed }).to_string()).unwrap();
        extensions.iter().map(Row::from).collect()
    }

    #[test]
    fn a_row_says_how_an_extension_is_and_what_comes_next() {
        assert_eq!(rows(Vec::new()), []);

        let healthy = Row {
            title: "Example".into(),
            detail: "1.2.0 \u{00B7} in Notes".into(),
            tone: "ok",
            label: "healthy",
            reason: "Service main is running.".into(),
            next: "Turn it off",
            command: "ocean extension disable example.a --project-id p-1".into(),
        };
        assert_eq!(rows(vec![listed("healthy", None)]), [healthy]);

        let stopped = &rows(vec![listed("circuit_open", Some("startup_timeout"))])[0];
        assert_eq!(
            (stopped.tone, stopped.label),
            ("degraded", "stopped after repeated failures")
        );
        assert!(stopped.reason.contains("was not ready in time"));
        assert_eq!(stopped.next, "Start it again");
    }

    #[test]
    fn a_missing_list_says_why() {
        for (status, body, expected) in [
            (404, "", "This daemon does not support extension listing"),
            (
                200,
                "<!doctype html>",
                "This daemon does not support extension listing",
            ),
            (
                503,
                r#"{"ok":false,"error":"extension_state_busy"}"#,
                "Being changed, try again",
            ),
            (502, "daemon unreachable", "The daemon cannot be reached"),
            (
                401,
                "",
                "Your Ocean session has ended. Reload the page and sign in again.",
            ),
        ] {
            assert_eq!(read(status, body), Err(expected.into()));
        }
    }
}
