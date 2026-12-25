//! The saved notes. Anybody may read them, and only the owner changes them.

use ocean_core::{NoteAnswer, SavedNote};
use reqwest::{Method, Url};
use serde_json::{json, Value};

use super::{owner::LIMIT, too_old, DaemonClient, OwnerError};

impl DaemonClient {
    /// The notes that fit `question`, the best first. Without one, the newest.
    pub async fn notes(&self, question: &str) -> Result<Vec<SavedNote>, String> {
        let request = self.http.get(format!("{}/v1/memory", self.base));
        let request = request.query(&[("q", question)]);
        let notes: Vec<Value> = self.ask("/memory", request, "/memories").await?;
        // An older daemon does not search, and its notes have no revision.
        let notes = notes.into_iter().map(serde_json::from_value);
        notes
            .collect::<Result<_, _>>()
            .map_err(|_| too_old("/memory"))
    }

    /// Save a note for the project of `folder`, or without one for all projects.
    pub async fn save_note(
        &self,
        text: &str,
        folder: Option<&str>,
    ) -> Result<NoteAnswer, OwnerError> {
        let body = Some(json!({ "text": text, "cwd": folder }));
        self.ask_owner(Method::POST, "/v1/memory", body, LIMIT)
            .await
    }

    /// Forget a note, if it still is what was shown.
    pub async fn forget_note(&self, note: &SavedNote) -> Result<(), OwnerError> {
        let mut url = Url::parse("http://ocean/v1/memory").expect("a fixed address");
        if let Ok(mut path) = url.path_segments_mut() {
            path.extend([&note.id, "forget"]);
        }
        let body = Some(json!({ "revision": note.revision }));
        self.ask_owner::<Value>(Method::POST, url.path(), body, LIMIT)
            .await
            .map(drop)
    }
}
