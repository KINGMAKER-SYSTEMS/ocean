//! What the owner sees of a chat that stays on their own computers: one short sentence
//! when that begins, one when it ends, and why nobody talks about it by voice.
//! `ocean_agent::local_only` decides it.

use axum::{http::StatusCode, Json};
use ocean_agent::AgentRuntime;
use ocean_agent_sdk::{AgentSessionId, AgentTurnEvent};
use ocean_core::SessionDetail;
use serde_json::{json, Value};

const STAYS: &str = "This chat stays on your own computers.";
const MAY_LEAVE: &str = "This chat no longer stays on your own computers.";
/// Short enough for the web app, which shows 120 characters of an error.
const NO_VOICE: &str = "This chat stays on your own computers, and a voice chat would leave them. \
                        Choose a hosted model to let it.";

/// Refuses a voice conversation about this chat, because its model would be told what the
/// chat says.
pub(crate) fn no_voice(
    runtime: &AgentRuntime,
    chat: Option<&SessionDetail>,
) -> Option<(StatusCode, Json<Value>)> {
    let stays = chat.is_some_and(|chat| runtime.stays_local(chat.id));
    stays.then(|| (StatusCode::CONFLICT, Json(json!({ "error": NO_VOICE }))))
}

pub(crate) fn told(session_id: AgentSessionId, local_only: bool) -> AgentTurnEvent {
    let text = if local_only { STAYS } else { MAY_LEAVE };
    AgentTurnEvent::Extension {
        extension: "ocean.local_only".into(),
        payload: json!({"local_only": local_only, "text": text}),
        scope: Some(session_id),
    }
}
