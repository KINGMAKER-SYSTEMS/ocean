//! Which chats there are. A connected device loads the newest ones, every other
//! host all of them: its search and its sections work on the whole list.

use std::future::Future;

use gloo_net::http::Request;
use leptos::prelude::*;
use serde::Deserialize;
use wasm_bindgen_futures::spawn_local;

use super::{percent_encode_query_component, Daemon, SessionSummary};

/// How many chats a connected device loads at first, and with each "More".
pub const CHATS_AT_A_TIME: usize = 30;

#[derive(Deserialize)]
struct Page {
    ok: bool,
    #[serde(default)]
    sessions: Vec<SessionSummary>,
    #[serde(default)]
    next_cursor: Option<String>,
    #[serde(default)]
    has_more: bool,
}

/// Load the `newest` chats, or every session.
///
/// The daemon paginates (OCEAN-250) and sorts by workspace root, so a project's
/// sessions can be on any page of the whole list. Bounded at 50 pages so that a
/// stuck cursor can never spin forever.
async fn load<Answer: Future<Output = Result<Page, String>>>(
    base: &str,
    newest: Option<usize>,
    get: impl Fn(String) -> Answer,
) -> Result<Vec<SessionSummary>, String> {
    let list = format!("{}/v1/agent/sessions", base.trim_end_matches('/'));
    let read = async |query: String| {
        let page = get(format!("{list}?{query}")).await?;
        page.ok
            .then_some(page)
            .ok_or_else(|| "sessions fetch not ok".to_string())
    };
    if let Some(count) = newest {
        let query = format!("newest_first=true&interactive=true&limit={count}");
        return Ok(read(query).await?.sessions);
    }
    let mut all = Vec::new();
    let mut query = "limit=1000".to_string();
    for _ in 0..50 {
        let page = read(query).await?;
        all.extend(page.sessions);
        let Some(next) = page
            .next_cursor
            .filter(|next| page.has_more && !next.is_empty())
        else {
            break;
        };
        query = format!(
            "limit=1000&cursor={}",
            percent_encode_query_component(&next)
        );
    }
    Ok(all)
}

async fn get(url: String) -> Result<Page, String> {
    let answer = Request::get(&url).send().await;
    let answer = answer.map_err(|error| format!("fetch: {error}"))?;
    answer
        .json()
        .await
        .map_err(|error| format!("decode: {error}"))
}

impl Daemon {
    /// Refresh the list. It claims the same global write ticket as the poll rail of
    /// the sessions panel.
    pub fn fetch_sessions(&self) {
        let claimed = self.claim_session_fetch_ticket();
        let daemon = self.clone();
        spawn_local(async move {
            let outcome = daemon.load_sessions().await;
            daemon.store_sessions_if_current(claimed, outcome);
        });
    }

    /// [`fetch_sessions`](Self::fetch_sessions), if somebody sees the list.
    pub fn refresh_chats(&self) {
        if self.device.may_ask() {
            self.fetch_sessions();
        }
    }

    pub async fn load_sessions(&self) -> Result<Vec<SessionSummary>, String> {
        let on_device = self.device.now().is_some();
        let newest = on_device.then(|| self.chats_wanted.get_untracked());
        load(&self.url.get_untracked(), newest, get).await
    }

    /// Whether a connected device may have more chats than it shows.
    pub fn has_more_chats(&self) -> bool {
        self.device.is_on() && self.session_list.with(Vec::len) >= self.chats_wanted.get()
    }

    pub fn load_more_chats(&self) {
        self.chats_wanted.update(|count| *count += CHATS_AT_A_TIME);
        self.fetch_sessions();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt as _;
    use std::cell::RefCell;

    /// The queries of one load from a daemon with three pages.
    fn queries(newest: Option<usize>) -> Vec<String> {
        let asked = RefCell::new(Vec::new());
        let answer = |url: String| {
            let query = url.strip_prefix("https://o.test/v1/agent/sessions?");
            asked.borrow_mut().push(query.unwrap().to_owned());
            let next = ["a&b=c+d/e?f#g %z", "z", ""][asked.borrow().len() - 1];
            async move {
                Ok(Page {
                    ok: true,
                    sessions: Vec::new(),
                    next_cursor: Some(next.into()),
                    has_more: !next.is_empty(),
                })
            }
        };
        let loaded = load("https://o.test/", newest, answer).now_or_never();
        assert!(loaded.unwrap().is_ok());
        asked.into_inner()
    }

    #[test]
    fn a_device_asks_for_one_page_and_every_other_host_for_all() {
        assert_eq!(
            queries(Some(CHATS_AT_A_TIME)),
            ["newest_first=true&interactive=true&limit=30"]
        );
        assert_eq!(
            queries(None),
            [
                "limit=1000",
                "limit=1000&cursor=a%26b%3Dc%2Bd%2Fe%3Ff%23g%20%25z",
                "limit=1000&cursor=z",
            ]
        );
    }

    #[test]
    fn more_is_offered_only_where_the_list_may_go_on() {
        let daemon = Daemon::dummy();
        let chat = serde_json::json!({ "id": "a", "title": "A" });
        let chat: SessionSummary = serde_json::from_value(chat).unwrap();
        daemon.session_list.set(vec![chat; CHATS_AT_A_TIME]);
        assert!(!daemon.has_more_chats(), "it has all of them");
        daemon.device.set_mode(Some(crate::device::DeviceMode {
            name: "Phone".into(),
            send: true,
            computer: "studio".into(),
        }));
        assert!(daemon.has_more_chats());
        daemon.session_list.update(|list| list.truncate(12));
        assert!(!daemon.has_more_chats());
    }
}
