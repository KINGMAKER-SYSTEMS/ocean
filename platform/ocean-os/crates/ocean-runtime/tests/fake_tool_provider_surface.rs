//! `FakeToolProvider::surface()` scripted rounds: the daemon's SurfacePatch SSE
//! bridge is live-tested against this provider (model `fake-surface`), so the
//! call id, canvas id and stop reasons are a fixture contract.

use futures::StreamExt;
use ocean_protocol::{
    AssistantMessageEvent, Content, Context, Model, Provider, StopReason, StreamOptions,
};
use ocean_runtime::{
    FakeToolProvider, FAKE_SURFACE_CALL_ID, FAKE_SURFACE_CANVAS_ID, FAKE_SURFACE_MODEL,
};

async fn next_round(provider: &FakeToolProvider) -> Vec<AssistantMessageEvent> {
    let model = Model::openai_compat("fake", FAKE_SURFACE_MODEL, "fake://local", 1000, 1000);
    let stream = provider
        .stream(&model, &Context::default(), &StreamOptions::default())
        .await
        .expect("the fake provider never fails to open a stream");
    stream
        .map(|event| event.expect("scripted events are all Ok"))
        .collect()
        .await
}

fn assert_clean_completion(events: &[AssistantMessageEvent]) {
    let [AssistantMessageEvent::TextDelta { delta, .. }, AssistantMessageEvent::Done { reason, message }] =
        events
    else {
        panic!("a completion round is a TextDelta then Done, got {events:?}");
    };
    assert_eq!(delta, "done");
    assert_eq!(*reason, StopReason::Stop);
    assert_eq!(message.stop_reason, StopReason::Stop);
}

#[tokio::test]
async fn round_one_is_a_single_surface_patch_tool_call() {
    let provider = FakeToolProvider::surface();
    let events = next_round(&provider).await;

    let [AssistantMessageEvent::Done { reason, message }] = events.as_slice() else {
        panic!("round 1 is exactly one Done event, got {events:?}");
    };
    assert_eq!(*reason, StopReason::ToolUse);
    assert_eq!(message.stop_reason, StopReason::ToolUse);

    let [Content::ToolCall {
        id,
        name,
        arguments,
        ..
    }] = message.content.as_slice()
    else {
        panic!("round 1 carries one ToolCall, got {:?}", message.content);
    };
    assert_eq!(id, FAKE_SURFACE_CALL_ID);
    assert_eq!(name, "surface_patch");
    assert_eq!(arguments["canvas_id"], FAKE_SURFACE_CANVAS_ID);
    let patches = arguments["patches"]
        .as_array()
        .expect("patches is an array");
    assert_eq!(patches.len(), 1);
    assert_eq!(patches[0]["op"], "upsert_component");
}

#[tokio::test]
async fn round_two_completes_cleanly() {
    let provider = FakeToolProvider::surface();
    let _ = next_round(&provider).await;
    assert_clean_completion(&next_round(&provider).await);
}

#[tokio::test]
async fn later_rounds_never_script_another_tool_call() {
    let provider = FakeToolProvider::surface();
    let _ = next_round(&provider).await;
    let _ = next_round(&provider).await;
    assert_clean_completion(&next_round(&provider).await);
}
