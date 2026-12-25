//! A newer version of this app, while the page of an older one is open.
//!
//! Each Ocean serves the app of its own version. The names of the files have a hash of
//! what is in them, and `index.html` names all of them. So this page is of the version
//! that is served now exactly if both name the same files. What the daemon says about
//! itself does not tell: the password proxy has an app of its own.

use std::collections::BTreeSet;

use futures_util::future::{join_all, select};
use gloo_net::http::Request;
use gloo_timers::future::TimeoutFuture;
use js_sys::Reflect;
use leptos::prelude::*;
use wasm_bindgen_futures::{spawn_local, JsFuture};
use web_sys::RequestCache;

use super::{unsent::storage, Daemon, RequestSnapshotState};
use crate::{device::in_time, tts};

/// Enough for some megabytes over a bad connection.
const LOOK_LIMIT_MS: u32 = 120_000;

/// The versions that this tab has had, in its storage.
const HAD: &str = "ocean.app.had";

/// While one of these is on the page, a person is busy with something that a reload
/// would end: an open question or setting, an upload, a chosen file, voice or a call.
const BUSY: &str = "dialog[open], [role='dialog']:not([hidden] *), \
                    [role='alertdialog']:not([hidden] *), [aria-busy='true'], \
                    .ocean-composer__attachment, .voice-plan, .voice-orb.is-recording, \
                    .voice-orb.is-transcribing, .voice-orb.is-live, .ocean-call, .ocean-livekit";

/// Where a person types. The numbers of a plot stand there from the start.
const TEXT_FIELDS: &str = "textarea, input:not([type='checkbox'], [type='radio'], \
                           [type='range'], .interactive-plot__number)";

/// The files of one version of the app.
type App = BTreeSet<String>;

#[derive(Clone, Copy)]
pub(super) struct AppUpdate {
    /// Another version is served, and all of it is here.
    is_ready: RwSignal<bool>,
    looking: RwSignal<bool>,
    look_again: RwSignal<bool>,
}

impl AppUpdate {
    pub(super) fn new() -> Self {
        Self {
            is_ready: RwSignal::new(false),
            looking: RwSignal::new(false),
            look_again: RwSignal::new(false),
        }
    }
}

impl Daemon {
    /// Take the version that is served now, if it is not the one of this page.
    pub(super) fn look_for_update(&self) {
        let AppUpdate {
            looking,
            look_again,
            ..
        } = self.app_update;
        look_again.set(true);
        if looking.get_untracked() {
            return;
        }
        looking.set(true);
        let daemon = self.clone();
        spawn_local(async move {
            while look_again.get_untracked() {
                look_again.set(false);
                let look = std::pin::pin!(daemon.compare_apps());
                select(look, TimeoutFuture::new(LOOK_LIMIT_MS)).await;
            }
            looking.set(false);
        });
    }

    async fn compare_apps(&self) {
        let own = own_app();
        let Some(served) = served_app().await else {
            return;
        };
        let is_other = !own.is_empty() && served != own;
        // Somebody may still be building it, or another Ocean may answer now. The old
        // page also stays until the new one can start at once.
        if is_other && !load(served.difference(&own)).await {
            return;
        }
        if is_other && !self.is_in_use() && !is_on_screen() && is_first_time(&own, &served) {
            reload();
            // The page ends here.
            std::future::pending::<()>().await;
        }
        self.app_update.is_ready.set(is_other);
    }

    /// Whether this page has something that a new one would not have.
    fn is_in_use(&self) -> bool {
        self.streaming.get_untracked()
            || untrack(|| self.has_waiting_words())
            || self.outbox.any_chat().is_some()
            || !self.pending_images.with_untracked(Vec::is_empty)
            || self
                .permission_view
                .with_untracked(|view| view.cards().len() + view.unconfirmed_ids().len() > 0)
            || self.has_to_answer()
    }

    /// Messages that only this page knows.
    fn has_waiting_words(&self) -> bool {
        !self.queued_prompts.with(Vec::is_empty)
            || !self.steering_prompts.with(Vec::is_empty)
            || self.outbox.has_first()
    }

    /// Whether a turn of this page still runs in any chat. Only this page can answer
    /// what it asks. A connected device can answer everything.
    fn has_to_answer(&self) -> bool {
        use RequestSnapshotState::{Cancelled, Completed, Errored};
        self.device.now().is_none()
            && self.decision_authority.with_untracked(|own| {
                self.request_list.with_untracked(|requests| {
                    requests.iter().any(|request| {
                        own.contains_key(&request.request_id)
                            && !matches!(request.state, Cancelled | Completed | Errored)
                    })
                })
            })
    }
}

/// The app that this page came from.
fn own_app() -> App {
    let head = window().document().and_then(|document| document.head());
    head.map(|head| app_of(&head.inner_html()))
        .unwrap_or_default()
}

/// The app that is served now. None if nobody answers, or somebody else.
async fn served_app() -> Option<App> {
    let page = in_time(Request::get("/").cache(RequestCache::NoCache)).await?;
    let app = app_of(&page.text().await.ok()?);
    (page.ok() && !app.is_empty()).then_some(app)
}

/// The files that the head of a page names.
fn app_of(page: &str) -> App {
    let head = page.split("</head>").next().unwrap_or_default();
    head.split(|sign: char| !(sign.is_ascii_alphanumeric() || "/-_.".contains(sign)))
        .filter(|word| is_app_file(word))
        .map(String::from)
        .collect()
}

/// A path like `/app-1a2b3c4d5e6f_bg.wasm`.
fn is_app_file(path: &str) -> bool {
    let Some((name, "js" | "wasm" | "css")) = path.rsplit_once('.') else {
        return false;
    };
    let name = name.strip_suffix("_bg").unwrap_or(name);
    let hash = name.rsplit_once('-').map_or("", |(_, hash)| hash);
    path.starts_with('/')
        && !path.starts_with("//")
        && hash.len() >= 8
        && hash.bytes().all(|digit| digit.is_ascii_hexdigit())
}

/// Put these files into the browser's store. False if one is missing.
async fn load(files: impl Iterator<Item = &String>) -> bool {
    let files = files.map(|file| async move {
        let answer: web_sys::Response = Request::get(file).send().await.ok()?.into();
        JsFuture::from(answer.array_buffer().ok()?).await.ok()?;
        answer.ok().then_some(())
    });
    join_all(files).await.iter().all(Option::is_some)
}

/// Whether something on the page would be lost with it.
fn is_on_screen() -> bool {
    let Some(document) = window().document() else {
        return true;
    };
    let fields = document.query_selector_all(TEXT_FIELDS);
    let has_text = fields.is_ok_and(|fields| {
        (0..fields.length())
            .filter_map(|place| fields.item(place))
            .filter_map(|field| Reflect::get(&field, &"value".into()).ok()?.as_string())
            .any(|text| !text.is_empty())
    });
    has_text || !matches!(document.query_selector(BUSY), Ok(None)) || tts::is_playing()
}

/// Whether this tab has not had `served` yet, which it will have now. Two Oceans can
/// answer behind one name in turn, so no version comes twice by itself.
fn is_first_time(own: &App, served: &App) -> bool {
    let Some(storage) = storage() else {
        return false;
    };
    let had = storage.get_item(HAD).ok().flatten().unwrap_or_default();
    let mut had: BTreeSet<App> = serde_json::from_str(&had).unwrap_or_default();
    if !had.insert(served.clone()) {
        return false;
    }
    had.insert(own.clone());
    let had = serde_json::to_string(&had).expect("names are JSON");
    storage.set_item(HAD, &had).is_ok()
}

fn reload() {
    let _ = window().location().reload();
}

/// Looks for a newer version whenever the person or the network is back. The line is
/// there if one is ready and did not start by itself.
#[component]
pub fn UpdateNotice(daemon: Daemon) -> impl IntoView {
    let daemon = StoredValue::new(daemon);
    let look = move || daemon.with_value(Daemon::look_for_update);
    let is_ready = daemon.with_value(|daemon| daemon.app_update.is_ready);
    let endpoint_ready = daemon.with_value(|daemon| daemon.endpoint_ready);
    // The browser can start an older page if the network was slow.
    Effect::new(move |_| {
        if endpoint_ready.get() {
            look();
        }
    });
    let seen = window_event_listener_untyped("visibilitychange", move |_| {
        if window()
            .document()
            .is_some_and(|document| !document.hidden())
        {
            look();
        }
    });
    let online = window_event_listener_untyped("online", move |_| look());
    on_cleanup(move || {
        seen.remove();
        online.remove();
    });
    let waits = Memo::new(move |_| daemon.with_value(Daemon::has_waiting_words));
    view! {
        <Show when=move || is_ready.get()>
            <div class="ocean-device-notice" role="status">
                <span>
                    {move || if waits.get() {
                        "Ocean has a new version. You can reload once your messages are sent."
                    } else {
                        "Ocean has a new version. A reload keeps your message, but not forms or added files."
                    }}
                </span>
                <button
                    type="button"
                    class="ocean-device-notice__do"
                    disabled=move || waits.get()
                    on:click=move |_| reload()
                >
                    "Reload"
                </button>
            </div>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::{DecisionGrant, PermissionView, RequestSnapshot, TurnImage, Unsent};

    /// A page as Trunk writes it, with this hash in the names.
    fn page(hash: &str) -> String {
        format!(
            r#"<head><link rel="manifest" href="/manifest.webmanifest" />
            <link rel="stylesheet" href="/tokens-0123456789abcdef.css"/>
            <script type="module">
            import init, * as bindings from '/ocean-surface-ui-{hash}.js';
            const wasm = await init({{ module_or_path: '/ocean-surface-ui-{hash}_bg.wasm' }});
            </script>
            <link rel="modulepreload" href="/ocean-surface-ui-{hash}.js">
            <script src="https://maps.example.com/api-aaaaaaaaaaaa.js"></script></head>
            <body><img src="/shown-aaaaaaaaaaaa.js"></body>"#
        )
    }

    fn app(hash: &str) -> App {
        app_of(&page(hash))
    }

    #[test]
    fn a_page_names_the_files_of_its_version() {
        let files = [
            "/ocean-surface-ui-aaaaaaaaaaaa.js",
            "/ocean-surface-ui-aaaaaaaaaaaa_bg.wasm",
            "/tokens-0123456789abcdef.css",
        ];
        assert_eq!(app("aaaaaaaaaaaa"), files.map(String::from).into());
        assert_eq!(app("aaaaaaaaaaaa"), app("aaaaaaaaaaaa"));
        assert_ne!(app("aaaaaaaaaaaa"), app("bbbbbbbbbbbb"));
        // Without quotes, as a tool that shortens pages leaves them.
        assert_eq!(
            app_of("<link href=/tokens-0123456789abcdef.css rel=stylesheet>").len(),
            1
        );
        for other in [
            "<h1>Sign in</h1>",
            r#"{"error":"page_not_found"}"#,
            "502 Bad Gateway",
            r#"<script src="/connect.js"></script>"#,
        ] {
            assert!(app_of(other).is_empty(), "{other}");
        }
    }

    /// How often a tab loads itself if each look finds the next of these versions.
    fn loads(start: &str, found: &[&str]) -> usize {
        let mut open = app(start);
        let mut loads = 0;
        for hash in found {
            let served = app(hash);
            if served != open && is_first_time(&open, &served) {
                open = served;
                loads += 1;
            }
        }
        loads
    }

    const A: &str = "aaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbb";
    const C: &str = "cccccccccccc";

    #[test]
    fn two_oceans_in_turn_make_one_reload() {
        assert_eq!(loads(A, &[B, A, B, A, B, A]), 1);
    }

    #[test]
    fn a_reload_that_brings_the_old_page_again_is_not_repeated() {
        assert!(is_first_time(&app(A), &app(B)));
        assert!(!is_first_time(&app(A), &app(B)));
    }

    #[test]
    fn every_new_version_comes_by_itself() {
        assert_eq!(loads(A, &[A, B, B, C, C]), 2);
    }

    #[test]
    fn a_page_with_something_to_lose_is_in_use() {
        let owner = Owner::new();
        owner.set();
        let is_used_after = |start: fn(&Daemon)| {
            let daemon = Daemon::dummy();
            start(&daemon);
            daemon.is_in_use()
        };
        assert!(!is_used_after(|_| ()));
        // A running turn.
        assert!(is_used_after(|daemon| daemon.streaming.set(true)));
        // A message that waits for the end of a turn.
        assert!(is_used_after(|daemon| {
            daemon.enqueue_prompt("a".into(), "a".into(), "surface-web");
        }));
        // A message without an answer.
        assert!(is_used_after(|daemon| {
            let id = "id".to_string();
            let message = Unsent::first(id, "a", "surface-web", vec![], "a".into(), false);
            daemon.outbox.begin(message);
        }));
        // A picture.
        assert!(is_used_after(|daemon| {
            let image = TurnImage {
                mime_type: "image/png".into(),
                data: String::new(),
            };
            daemon.pending_images.set(vec![image]);
        }));
        // A question.
        assert!(is_used_after(|daemon| {
            let view = PermissionView::unavailable(String::new(), vec!["question".into()]);
            daemon.permission_view.set(view);
        }));
    }

    #[test]
    fn a_turn_that_only_this_page_can_answer_keeps_it() {
        let owner = Owner::new();
        owner.set();
        let daemon = Daemon::dummy();
        daemon.decision_authority.update(|own| {
            let grant = DecisionGrant {
                token: "t".into(),
                session_id: "elsewhere".into(),
            };
            own.insert("turn".into(), grant);
        });
        let request = |state| {
            let mut request: RequestSnapshot = serde_json::from_value(serde_json::json!({
                "request_id": "turn", "state": "running",
            }))
            .unwrap();
            request.state = state;
            vec![request]
        };
        daemon
            .request_list
            .set(request(RequestSnapshotState::WaitingForPermission));
        assert!(daemon.is_in_use());
        daemon
            .request_list
            .set(request(RequestSnapshotState::Completed));
        assert!(!daemon.is_in_use());
    }

    #[test]
    fn a_question_on_top_of_the_page_keeps_it() {
        let question = include_str!("../room_close.rs");
        assert!(question.contains(r#"role="alertdialog""#));
        for role in ["dialog", "alertdialog"] {
            assert!(BUSY.contains(&format!("[role='{role}']")), "{role}");
        }
    }

    #[test]
    fn the_page_has_what_the_selectors_name() {
        let sources = [
            include_str!("../app.rs"),
            include_str!("../call.rs"),
            include_str!("../livekit.rs"),
            include_str!("../voice/mod.rs"),
            include_str!("../components/interactive_plot.rs"),
        ]
        .concat();
        let classes = [BUSY, TEXT_FIELDS].join(" ");
        let classes = classes
            .split(|sign: char| !(sign.is_ascii_alphanumeric() || "-_.".contains(sign)))
            .flat_map(|word| word.split('.').skip(1));
        let mut count = 0;
        for class in classes {
            assert!(sources.contains(class), "{class}");
            count += 1;
        }
        assert_eq!(count, 11);
    }
}
