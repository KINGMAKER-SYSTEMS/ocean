//! What the owner sees of a chat that stays on their own computers: one short sentence
//! when that begins, and one when it ends. `ocean_agent::local_only` decides it.

use ocean_agent_sdk::{AgentSessionId, AgentTurnEvent};
use serde_json::json;

const STAYS: &str = "This chat stays on your own computers.";
const MAY_LEAVE: &str = "This chat no longer stays on your own computers.";

pub(crate) fn told(session_id: AgentSessionId, local_only: bool) -> AgentTurnEvent {
    let text = if local_only { STAYS } else { MAY_LEAVE };
    AgentTurnEvent::Extension {
        extension: "ocean.local_only".into(),
        payload: json!({"local_only": local_only, "text": text}),
        scope: Some(session_id),
    }
}
