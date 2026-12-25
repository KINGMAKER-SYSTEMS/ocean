//! Reading a session in pages. It opens at its newest messages; the ones before
//! them are read when the reader comes near.

use gloo_net::http::Request;
use leptos::prelude::*;
use wasm_bindgen_futures::spawn_local;

use super::{
    concise_error, encode_path_segment, turns_from_session_transcript, unmount_component, Daemon,
    SessionDetail, SessionDetailResponse,
};
use crate::model::Turn;
use crate::older::{BeforeInsert, OlderRows};

/// Messages a session opens with, and reads back at a time.
pub(super) const SESSION_PAGE: usize = 200;

/// `limit` messages of a session: the newest ones, or those `before` the message
/// an earlier page began with, or all `from` that message on.
fn session_url(base: &str, id: &str, limit: usize, at: Option<(&str, &str)>) -> String {
    let at = at.map(|(side, start)| format!("&{side}={}", encode_path_segment(start)));
    format!(
        "{}/v1/sessions/{}?limit={limit}{}",
        base.trim_end_matches('/'),
        encode_path_segment(id),
        at.unwrap_or_default()
    )
}

/// Read part of a session, named as in [`session_url`].
pub(super) async fn fetch_session(
    base: &str,
    id: &str,
    limit: usize,
    at: Option<(&str, &str)>,
) -> Result<SessionDetail, String> {
    let resp = Request::get(&session_url(base, id, limit, at))
        .send()
        .await
        .map_err(|error| format!("session fetch error: {error}"))?;
    if !resp.ok() {
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("session fetch rejected: {}", concise_error(&text)));
    }
    let response = resp
        .json::<SessionDetailResponse>()
        .await
        .map_err(|error| format!("session decode error: {error}"))?;
    if !response.ok {
        return Err(response.error.unwrap_or_else(|| "unknown error".into()));
    }
    let detail = response
        .session
        .ok_or_else(|| "session snapshot missing".to_string())?;
    if detail.id != id {
        return Err("session snapshot id mismatch".into());
    }
    Ok(detail)
}

impl Daemon {
    /// The title of a chat that is not in the list.
    pub async fn chat_title(&self, id: &str) -> Option<String> {
        let detail = fetch_session(&self.url.get_untracked(), id, 1, None).await;
        detail.ok().map(|detail| detail.title)
    }
}

/// Load the turns of one run for read-only display (room work cards): `run`
/// picks them out once their prompt is among the turns read. The session
/// belongs to this daemon's owner; nothing here crosses federation.
pub async fn fetch_run_turns(
    base: &str,
    session_id: &str,
    run: impl Fn(&[Turn]) -> Option<Vec<Turn>>,
) -> Result<Vec<Turn>, String> {
    let mut turns = Vec::new();
    let mut start: Option<String> = None;
    loop {
        let before = start.as_deref().map(|start| ("before", start));
        let page = fetch_session(base, session_id, SESSION_PAGE, before).await?;
        let (older, _) = turns_from_session_transcript(page.transcript, &page.tool_context, &[]);
        turns.splice(0..0, older);
        if let Some(run) = run(&turns) {
            return Ok(run);
        }
        start = page.transcript_start.filter(|_| page.has_older);
        if start.is_none() {
            return Ok(Vec::new());
        }
    }
}

/// One page of turns read back.
#[derive(Clone)]
pub struct TurnPage {
    /// The message it begins with, as the daemon names it.
    pub start: String,
    pub turns: ArcRwSignal<Vec<Turn>>,
}

/// What comes before [`Daemon::turns`].
#[derive(Clone, Copy)]
pub struct OlderTurns {
    /// The message [`Daemon::turns`] begin with, as the daemon names it. `None`
    /// until a read said so, and with a daemon that always sends whole sessions.
    start: RwSignal<Option<String>>,
    /// The pages read back, oldest first.
    pub pages: RwSignal<Vec<TurnPage>>,
    /// What comes before those.
    pub(crate) rows: RwSignal<OlderRows>,
}

impl OlderTurns {
    pub(super) fn new() -> Self {
        Self {
            start: RwSignal::new(None),
            pages: RwSignal::new(Vec::new()),
            rows: RwSignal::new(OlderRows::None),
        }
    }

    pub(super) fn start(self) -> Option<String> {
        self.start.get_untracked()
    }

    /// [`Daemon::turns`] were replaced and now begin with `start`. If they did
    /// before, the pages in front still meet them.
    pub(super) fn meet(self, start: Option<String>, has_older: bool) {
        if start.is_some() && start == self.start() {
            return;
        }
        self.start.set(start);
        self.pages.set(Vec::new());
        self.rows.set(OlderRows::remain(has_older));
    }

    /// The message everything loaded begins with.
    fn oldest(self) -> Option<String> {
        self.pages
            .with_untracked(|pages| pages.first().map(|page| page.start.clone()))
            .or_else(|| self.start())
    }

    fn put_in_front(self, page: SessionDetail) {
        let (turns, _) = turns_from_session_transcript(page.transcript, &page.tool_context, &[]);
        if let Some(start) = page.transcript_start {
            let turns = ArcRwSignal::new(turns);
            self.pages
                .update(|pages| pages.insert(0, TurnPage { start, turns }));
        }
        self.rows.set(OlderRows::remain(page.has_older));
    }

    /// Take out a component that was unmounted, or is drawn again further down.
    pub(super) fn unmount(self, component_id: &str) {
        for page in self.pages.get_untracked() {
            page.turns
                .maybe_update(|turns| unmount_component(turns, component_id));
        }
    }
}

impl Daemon {
    /// Put the page of turns before the loaded ones in front of them, one page at
    /// a time. `before_insert` runs right before they appear.
    pub(crate) fn load_older_turns(&self, before_insert: BeforeInsert) {
        let older = self.older_turns;
        let (Some(id), Some(start)) = (self.session_id.get_untracked(), older.oldest()) else {
            return;
        };
        if !OlderRows::claim(older.rows) {
            return;
        }
        let base = self.url.get_untracked();
        let session_id = self.session_id;
        spawn_local(async move {
            let before = Some(("before", start.as_str()));
            let page = fetch_session(&base, &id, SESSION_PAGE, before).await;
            // Another session, or the transcript was read again meanwhile.
            if session_id.get_untracked() != Some(id) || older.oldest().as_ref() != Some(&start) {
                return;
            }
            match page {
                Ok(page) => {
                    before_insert();
                    older.put_in_front(page);
                }
                Err(error) => {
                    log::warn!("older messages did not load: {error}");
                    older.rows.set(OlderRows::Failed);
                }
            }
        });
    }

    /// Drop every loaded turn.
    pub fn clear_transcript(&self) {
        self.turns.set(Vec::new());
        self.older_turns.meet(None, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Block;
    use serde_json::json;

    /// The daemon's answer for messages `rows` of a session.
    fn read(rows: std::ops::Range<usize>) -> SessionDetail {
        let transcript: Vec<_> = rows
            .clone()
            .map(|row| json!({"role": "user", "text": row.to_string()}))
            .collect();
        serde_json::from_value(json!({
            "id": "s1", "title": "Long", "model": "fake-ok",
            "transcript": transcript,
            "transcript_start": format!("{}-1700000000000", rows.start),
            "has_older": rows.start > 0,
        }))
        .expect("session detail decodes")
    }

    fn texts(turns: &[Turn]) -> Vec<String> {
        turns
            .iter()
            .map(|turn| match &turn.blocks[..] {
                [Block::Text(text)] => text.clone(),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    fn loaded(older: OlderTurns) -> Vec<String> {
        let pages = older.pages.get_untracked();
        pages
            .iter()
            .flat_map(|page| page.turns.with_untracked(|turns| texts(turns)))
            .collect()
    }

    #[test]
    fn a_session_is_read_by_the_window_and_never_whole() {
        assert_eq!(
            session_url("https://surface.test/", "a/b", 200, None),
            "https://surface.test/v1/sessions/a%2Fb?limit=200"
        );
        assert_eq!(
            session_url("", "s1", 200, Some(("before", "12-1700&x"))),
            "/v1/sessions/s1?limit=200&before=12-1700%26x"
        );
    }

    #[test]
    fn pages_join_in_front_until_the_first_message() {
        let older = OlderTurns::new();
        let opened = read(6..9);
        older.meet(opened.transcript_start, opened.has_older);
        assert_eq!(older.rows.get_untracked(), OlderRows::Unread);
        assert_eq!(older.oldest().as_deref(), Some("6-1700000000000"));

        older.put_in_front(read(2..6));
        assert_eq!(older.oldest().as_deref(), Some("2-1700000000000"));
        older.put_in_front(read(0..2));
        assert_eq!(loaded(older), ["0", "1", "2", "3", "4", "5"]);
        assert_eq!(older.rows.get_untracked(), OlderRows::None);
    }

    /// A reconnect reads the live window again. A reader in the history keeps
    /// their place as long as it begins where it did.
    #[test]
    fn a_window_read_again_keeps_the_pages_it_still_meets() {
        let older = OlderTurns::new();
        older.meet(read(6..9).transcript_start, true);
        older.put_in_front(read(2..6));

        older.meet(read(6..12).transcript_start, true);
        assert_eq!(loaded(older).len(), 4);
        assert_eq!(older.oldest().as_deref(), Some("2-1700000000000"));

        older.meet(read(9..12).transcript_start, true);
        assert!(loaded(older).is_empty(), "messages 6 to 8 would be missing");
        assert_eq!(older.rows.get_untracked(), OlderRows::Unread);
        assert_eq!(older.oldest().as_deref(), Some("9-1700000000000"));
    }

    /// The messages before the window can be gone by the time they are asked
    /// for: an ordinary session keeps only its newest ones.
    #[test]
    fn an_empty_page_ends_the_reading() {
        let older = OlderTurns::new();
        older.meet(read(6..9).transcript_start, true);
        let mut gone = read(0..0);
        gone.transcript_start = None;
        older.put_in_front(gone);
        assert!(older.pages.with_untracked(Vec::is_empty));
        assert_eq!(older.rows.get_untracked(), OlderRows::None);
    }

    /// An older daemon knows no windows and answers with the whole session.
    #[test]
    fn a_whole_session_has_nothing_older() {
        let whole: SessionDetail =
            serde_json::from_value(json!({"id": "s1", "title": "Old", "model": "fake-ok"}))
                .expect("legacy session detail decodes");
        let older = OlderTurns::new();
        older.meet(whole.transcript_start, whole.has_older);
        assert_eq!(older.rows.get_untracked(), OlderRows::None);
        assert_eq!(older.oldest(), None);
    }
}
