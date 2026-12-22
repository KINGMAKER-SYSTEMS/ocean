use ocean_hooks::{HookContext, HookEvent, HookPayload};
use serde_json::{json, Value};

/// Every `HookEvent` variant. The exhaustive match fails to compile when a new
/// variant is added, forcing this list to be updated.
fn all_events() -> Vec<HookEvent> {
    let events = vec![HookEvent::Stop];
    for event in &events {
        match event {
            HookEvent::Stop => {}
        }
    }
    events
}

#[test]
fn new_copies_context_fields_for_every_event() {
    let mut context = HookContext::new("/tmp/x", "ses_1");
    for with_metadata in [false, true] {
        if with_metadata {
            context.metadata.insert("plugin".into(), json!({"k": 1}));
        }
        for event in all_events() {
            for stop_hook_active in [true, false] {
                let payload = HookPayload::new(event, &context, stop_hook_active);
                assert_eq!(payload.hook_event_name, event.as_str());
                assert_eq!(payload.cwd, "/tmp/x");
                assert_eq!(payload.session_id, "ses_1");
                assert_eq!(payload.stop_hook_active, stop_hook_active);
                assert_eq!(payload.metadata, context.metadata);
            }
        }
    }
}

#[test]
fn json_omits_empty_metadata_and_includes_it_when_set() {
    let mut context = HookContext::new("/tmp/x", "ses_1");
    for event in all_events() {
        for stop_hook_active in [true, false] {
            let empty = HookPayload::new(event, &context, stop_hook_active);
            let value = serde_json::to_value(&empty).unwrap();
            let object = value.as_object().unwrap();
            assert!(!object.contains_key("metadata"));
            assert_eq!(object["hook_event_name"], event.as_str());
            assert_eq!(object["cwd"], "/tmp/x");
            assert_eq!(object["session_id"], "ses_1");
            assert_eq!(object["stop_hook_active"], stop_hook_active);
            let back: HookPayload = serde_json::from_value(value).unwrap();
            assert_eq!(back, empty);
        }
    }

    context.metadata.insert("source".into(), json!("unit"));
    for event in all_events() {
        for stop_hook_active in [true, false] {
            let payload = HookPayload::new(event, &context, stop_hook_active);
            let text = serde_json::to_string(&payload).unwrap();
            let value: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(value["metadata"], json!({"source": "unit"}));
            let back: HookPayload = serde_json::from_str(&text).unwrap();
            assert_eq!(back, payload);
        }
    }
}
