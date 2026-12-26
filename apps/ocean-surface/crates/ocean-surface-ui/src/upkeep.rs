//! One quiet line while something is wrong with Ocean itself: a full disk, a copy that
//! failed, a mistake in its settings. `GET /v1/status` has a sentence for each. The door
//! for connected devices does not let that through, so they do not ask.

use std::time::Duration;

use gloo_net::http::Request;
use leptos::prelude::*;
use serde::Deserialize;
use wasm_bindgen_futures::spawn_local;

use crate::daemon::Daemon;
use crate::device::{in_time, Feature};

const EVERY: Duration = Duration::from_secs(60);

#[derive(Deserialize)]
struct Status {
    /// None from an Ocean that has no sentences yet.
    #[serde(default)]
    messages: Vec<String>,
}

/// What Ocean says is wrong, or None if it did not answer.
async fn ask(base: &str) -> Option<Vec<String>> {
    let url = format!("{}/v1/status", base.trim_end_matches('/'));
    let answer = in_time(Request::get(&url)).await?;
    listed(&answer.text().await.ok()?)
}

fn listed(answer: &str) -> Option<Vec<String>> {
    let status: Status = serde_json::from_str(answer).ok()?;
    Some(status.messages)
}

/// The line, unless the person has dismissed exactly this.
fn line(wrong: &[String], dismissed: &[String]) -> Option<String> {
    let first = wrong.first().filter(|_| wrong != dismissed)?;
    Some(match wrong.len() - 1 {
        0 => first.clone(),
        more => format!("{first} And {more} more, see /status in the terminal."),
    })
}

#[component]
pub fn UpkeepNotice(daemon: Daemon) -> impl IntoView {
    let (base, device, ready) = (daemon.url, daemon.device, daemon.endpoint_ready);
    let wrong = RwSignal::new(Vec::new());
    let dismissed = RwSignal::new(Vec::new());
    let look = move || {
        if !untrack(|| device.offers(Feature::Upkeep)) {
            return;
        }
        spawn_local(async move {
            if let Some(now) = ask(&base.get_untracked()).await {
                wrong.set(now);
            }
        });
    };
    Effect::new(move |_| {
        if ready.get() {
            look();
        }
    });
    if let Ok(timer) = set_interval_with_handle(look, EVERY) {
        on_cleanup(move || timer.clear());
    }
    let line = Memo::new(move |_| wrong.with(|wrong| dismissed.with(|gone| line(wrong, gone))));
    view! {
        <Show when=move || line.with(Option::is_some)>
            <div class="ocean-device-notice" role="status">
                <span>{move || line.get()}</span>
                <button
                    type="button"
                    class="ocean-device-notice__close"
                    aria-label="Dismiss"
                    on:click=move |_| dismissed.set(wrong.get_untracked())
                >
                    <crate::icons::Close />
                </button>
            </div>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_is_there_only_while_something_is_wrong() {
        let read = |answer: &str| listed(answer);
        assert_eq!(
            read(r#"{"ok":true,"all_right":true,"messages":[]}"#),
            Some(vec![])
        );
        assert_eq!(read(r#"{"ok":true,"all_right":false}"#), Some(vec![]));
        assert_eq!(read("<html>"), None);
        let refusal = r#"{"error":"not_for_devices","messages":null}"#;
        assert_eq!(read(refusal), None);

        assert_eq!(line(&[], &[]), None);
        let disk = vec!["Less than 5 GB are free.".to_string()];
        assert_eq!(
            line(&disk, &[]).as_deref(),
            Some("Less than 5 GB are free.")
        );
        assert_eq!(line(&disk, &disk), None);
        let both = [disk.clone(), vec!["No copy.".into()]].concat();
        assert_eq!(
            line(&both, &disk).as_deref(),
            Some("Less than 5 GB are free. And 1 more, see /status in the terminal.")
        );
    }
}
