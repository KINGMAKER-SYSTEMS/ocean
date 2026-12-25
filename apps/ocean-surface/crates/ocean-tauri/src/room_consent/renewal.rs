//! Approving an edited agent again in every room that waits for it.
//!
//! The page names only the agent folder. Rust reads from the daemon what changed and
//! where, shows that in one native dialog, and approves exactly the definition and
//! the rooms it showed: the daemon refuses when the folder changed again meanwhile. Each room
//! keeps the rights that the agent has there. Nothing is held between commands, so
//! navigation has nothing to cancel.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    blocking, capability_line, dialog_label, main_window, native_confirm, valid_digest, valid_key,
    ConsentBroker, ConsentState, OutcomeState, MAX_DIALOG_CAPS_CHARS, MAX_DIALOG_LABEL_CHARS,
};
use crate::daemon_transport::{encode_segment, DaemonRequest, Method, SendError};

#[derive(Debug, Clone, Deserialize)]
struct FileChange {
    path: String,
    change: String,
}

#[derive(Debug, Clone, Deserialize)]
struct Room {
    room_id: String,
    room_name: String,
    renewable: bool,
    changed_files: Option<Vec<FileChange>>,
    added_capabilities: Vec<String>,
    kept_grants: Vec<String>,
    dropped_grants: Vec<String>,
}

/// What the daemon says of the folder and of the rooms that wait for it.
#[derive(Debug, Clone, Deserialize)]
struct Changes {
    package_id: String,
    display_name: String,
    definition_digest: String,
    rooms: Vec<Room>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RenewalOutcome {
    state: OutcomeState,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    /// The daemon's own list: each room, and whether the agent is back in it.
    rooms: Vec<Value>,
}

impl RenewalOutcome {
    fn without_rooms(state: OutcomeState, code: Option<&str>) -> Self {
        Self {
            state,
            code: code.map(str::to_string),
            rooms: Vec::new(),
        }
    }
}

fn bounded_line(items: impl Iterator<Item = String>) -> String {
    let items: Vec<String> = items
        .map(|item| dialog_label(&item, MAX_DIALOG_LABEL_CHARS))
        .collect();
    capability_line(&items)
}

impl Changes {
    /// The text of the native dialog, built only from the daemon's answer. Names in
    /// it are labels and cannot add a line.
    fn dialog_text(&self) -> (String, String) {
        let one_each = |of: fn(&Room) -> Vec<String>| {
            let mut all: Vec<String> = self.rooms.iter().flat_map(of).collect();
            all.sort();
            all.dedup();
            bounded_line(all.into_iter())
        };
        let unknown = self.rooms.iter().any(|room| room.changed_files.is_none());
        let files = one_each(|room| {
            let files = room.changed_files.iter().flatten();
            files
                .map(|file| format!("{} ({})", file.path, file.change))
                .collect()
        });
        let rooms = self.rooms.iter().map(|room| {
            let grants = dialog_label(&capability_line(&room.kept_grants), MAX_DIALOG_CAPS_CHARS);
            format!(
                "  {}: {grants}",
                dialog_label(&room.room_name, MAX_DIALOG_LABEL_CHARS)
            )
        });
        let title = match dialog_label(&self.display_name, MAX_DIALOG_LABEL_CHARS) {
            name if name.is_empty() => self.package_id.clone(),
            name => name,
        };
        let message =
            format!(
            "Package: {}\nChanged files: {files}{}\nNewly asks for (stays off): {}\nLoses: {}\n\
             Rooms and the grants it keeps there:\n{}\nDigest: {}",
            self.package_id,
            if unknown { ", and others not known" } else { "" },
            one_each(|room| room.added_capabilities.clone()),
            one_each(|room| room.dropped_grants.clone()),
            rooms.collect::<Vec<_>>().join("\n"),
            self.definition_digest,
        );
        (title, message)
    }
}

/// The rooms that one dialog can name; the rest wait for the next approval.
const MAX_DIALOG_ROOMS: usize = 20;

impl ConsentBroker {
    /// What changed, for the rooms that wait. Nothing privileged is sent.
    fn agent_changes(&self, package_id: &str) -> Result<Changes, String> {
        self.endpoint()?;
        if !valid_key(package_id) {
            return Err("invalid_request".into());
        }
        let path = renewal_path(package_id);
        let reply = match self
            .transport
            .send(&DaemonRequest::public(Method::Get, path, None))
        {
            Ok(reply) => reply,
            Err(SendError::NotSent(code) | SendError::BadReply(code)) => return Err(code.into()),
            Err(SendError::Unknown) => return Err("daemon_unreachable".into()),
        };
        if reply.status != 200 {
            return Err("preview_refused".into());
        }
        let mut changes: Changes = serde_json::from_value(Value::Object(reply.body))
            .map_err(|_| "invalid_preview".to_string())?;
        if changes.package_id != package_id || !valid_digest(&changes.definition_digest) {
            return Err("invalid_preview".into());
        }
        changes.rooms.retain(|room| room.renewable);
        changes.rooms.truncate(MAX_DIALOG_ROOMS);
        if changes.rooms.is_empty() {
            return Err("nothing_to_renew".into());
        }
        Ok(changes)
    }

    /// Approve what the dialog showed.
    fn renew_agent(&self, changes: &Changes) -> RenewalOutcome {
        let shown: Vec<_> = changes.rooms.iter().map(|room| &room.room_id).collect();
        let body = json!({
            "expected_definition_digest": changes.definition_digest,
            "room_ids": shown,
        });
        let request = DaemonRequest::operator(
            Method::Post,
            renewal_path(&changes.package_id),
            Some(body.to_string()),
        );
        match self.transport.send(&request) {
            Ok(reply) if reply.status == 200 => RenewalOutcome {
                state: OutcomeState::Applied,
                code: None,
                rooms: reply
                    .body
                    .get("rooms")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
            },
            Ok(reply) => {
                let code = reply.body.get("error").and_then(Value::as_str);
                let code = code.filter(|code| code.len() <= 64).unwrap_or("refused");
                RenewalOutcome::without_rooms(OutcomeState::Refused, Some(code))
            }
            Err(SendError::NotSent(code)) => {
                RenewalOutcome::without_rooms(OutcomeState::Refused, Some(code))
            }
            Err(SendError::BadReply(_) | SendError::Unknown) => {
                RenewalOutcome::without_rooms(OutcomeState::Unknown, None)
            }
        }
    }
}

fn renewal_path(package_id: &str) -> String {
    format!("/v1/rooms/agents/{}/renewal", encode_segment(package_id))
}

#[tauri::command]
pub(crate) async fn room_agent_renew(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    state: tauri::State<'_, ConsentState>,
    package_id: String,
) -> Result<RenewalOutcome, String> {
    main_window(&window)?;
    let broker = state.0.clone();
    let changes = blocking(move || broker.agent_changes(package_id.trim())).await??;
    let (title, message) = changes.dialog_text();
    if !native_confirm(&app, title, message, "Approve again", false).await {
        return Ok(RenewalOutcome::without_rooms(OutcomeState::Declined, None));
    }
    let broker = state.0.clone();
    blocking(move || broker.renew_agent(&changes)).await
}

#[cfg(all(test, any(unix, windows)))]
mod tests;
