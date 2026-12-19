use ocean_agent_sdk::{
    AgentSessionId, AgentTurnEvent, AgentTurnId, ContextUsage, LonghouseEvent, ToolCallId,
    CONTEXT_SOURCE_FINAL_ROUND, CONTEXT_SOURCE_LAST_COMPLETED_ROUND,
};
use uuid::Uuid;

#[test]
fn only_last_completed_round_usage_is_a_floor() {
    for (source, expected) in [
        (CONTEXT_SOURCE_LAST_COMPLETED_ROUND, true),
        (CONTEXT_SOURCE_FINAL_ROUND, false),
        ("unknown", false),
    ] {
        let usage = ContextUsage {
            used_tokens: 500,
            context_window: 4096,
            source: source.into(),
            measured_at_ms: 0,
        };
        assert_eq!(usage.is_floor(), expected, "source = {source}");
    }
}

#[test]
fn ids_preserve_the_uuid_and_its_display() {
    let uuid = Uuid::new_v4();

    let session = AgentSessionId::from(uuid);
    assert_eq!(session.inner(), uuid);
    assert_eq!(Uuid::from(session), uuid);
    assert_eq!(session.to_string(), uuid.to_string());

    let turn = AgentTurnId::from(uuid);
    assert_eq!(turn.inner(), uuid);
    assert_eq!(Uuid::from(turn), uuid);
    assert_eq!(turn.to_string(), uuid.to_string());

    let call = ToolCallId::from(uuid);
    assert_eq!(call.inner(), uuid);
    assert_eq!(call.to_string(), uuid.to_string());
    assert_eq!(Uuid::from(call), uuid);
}

#[test]
fn longhouse_wrappers_preserve_the_event_with_or_without_session_scope() {
    let sid = AgentSessionId::new_v4();
    let topic_id = Uuid::new_v4();
    let event = LonghouseEvent::TopicClosed { topic_id };

    for (wrapped, expected_scope) in [
        (event.clone().into_turn_event_scoped(sid), Some(sid)),
        (event.into_turn_event(), None),
    ] {
        let AgentTurnEvent::Extension { scope, .. } = &wrapped else {
            panic!("expected a Longhouse extension");
        };
        assert_eq!(*scope, expected_scope);
        assert!(matches!(
            LonghouseEvent::from_turn_event(&wrapped),
            Some(LonghouseEvent::TopicClosed { topic_id: recovered }) if recovered == topic_id
        ));
    }
}
