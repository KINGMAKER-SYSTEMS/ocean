//! Chats that get a title: from the turn that starts the work, or from the small
//! model that `AgentRuntime` asks. The clients that show a chat hear of it at
//! once, as they do when a person renames it.

use ocean_agent::{SessionOperationLease, TitleSource};
use ocean_agent_sdk::{AgentSessionId, AgentTurnEvent};
use ocean_core::SessionId;
use serde_json::json;

use crate::{
    bus::{AgentEventBus, EventBus},
    emit_agent, AppState,
};

/// Announce every title that a model writes from now on.
pub(super) fn announce_written(state: &AppState) {
    let (events, agent_events) = (state.events.clone(), state.agent_events.clone());
    state.runtime.on_title(move |id: SessionId, title: &str| {
        let auto = Some(TitleSource::Auto);
        emit(
            &events,
            &agent_events,
            AgentSessionId(id),
            Some(title),
            auto,
        );
    });
}

/// Give the chat of a turn the title that came with it. The turn runs either way.
pub(super) fn give(state: &AppState, lease: &SessionOperationLease, title: &str) {
    let id = lease.session_id();
    match state.runtime.give_session_title_with_lease(lease, title) {
        Ok(Some(title)) => {
            let given = Some(TitleSource::User);
            announce(state, AgentSessionId(id), Some(&title), given);
        }
        Ok(None) => {}
        Err(error) => tracing::warn!(session_id = %id, %error, "a chat did not get its title"),
    }
}

/// Tell the chat's own event stream. Its lane is held meanwhile, so titles arrive
/// in the order in which they were saved.
pub(super) fn announce(
    state: &AppState,
    id: AgentSessionId,
    title: Option<&str>,
    source: Option<TitleSource>,
) {
    emit(&state.events, &state.agent_events, id, title, source);
}

fn emit(
    events: &EventBus,
    agent_events: &AgentEventBus,
    id: AgentSessionId,
    title: Option<&str>,
    source: Option<TitleSource>,
) {
    let changed = AgentTurnEvent::Extension {
        extension: "ocean.session_title_changed".into(),
        payload: json!({ "session_id": id, "title": title, "title_source": source }),
        scope: Some(id),
    };
    emit_agent(events, agent_events, id, changed);
}
