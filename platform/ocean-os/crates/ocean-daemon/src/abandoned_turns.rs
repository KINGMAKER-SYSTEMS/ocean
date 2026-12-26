//! What stays in a chat of a turn whose caller goes away in the middle of the reply.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use axum::extract::State;
use futures::{stream, StreamExt as _};
use ocean_core::{PromptRequest, SessionId};
use ocean_protocol::{
    AssistantMessageEvent, AssistantMessageEventStream, Context, Model, Provider, StreamOptions,
};
use serde_json::json;
use tokio::sync::Notify;

use crate::{prompt, tests::permission_test_state, turn_agent::PlainTurn};

/// Shows half an answer and hangs. It notifies once that text was read.
struct HalfAnAnswer(Arc<Notify>);

#[async_trait]
impl Provider for HalfAnAnswer {
    async fn stream(
        &self,
        _: &Model,
        _: &Context,
        _: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let read = self.0.clone();
        let half = stream::iter([Ok(AssistantMessageEvent::TextDelta {
            content_index: 0,
            delta: "Half an answer.".into(),
        })]);
        let hangs = stream::once(async move {
            read.notify_one();
            std::future::pending().await
        });
        Ok(Box::pin(half.chain(hangs)))
    }
}

/// `/v1/prompt` runs its turn inside of the request.
#[tokio::test]
async fn a_caller_that_hangs_up_leaves_the_half_answer_in_the_chat() {
    let mut state = permission_test_state();
    let read = Arc::new(Notify::new());
    let runtime = Arc::get_mut(&mut state.runtime).expect("runtime not yet shared");
    runtime.set_test_turn_provider(Arc::new(HalfAnAnswer(read.clone())));
    runtime.set_model(ocean_runtime::FAKE_TOOL_MODEL).unwrap();
    let session = SessionId::new_v4();
    let request: PromptRequest = serde_json::from_value(json!({
        "prompt": "work", "cwd": env!("CARGO_MANIFEST_DIR"), "session_id": session,
        "create_if_missing": true, "client_type": "test",
    }))
    .unwrap();

    let mut call = Box::pin(prompt(State(state.clone()), PlainTurn(request)));
    let shown = async {
        tokio::select! {
            (_, answer) = &mut call => panic!("it ended: {}", answer.stderr),
            () = read.notified() => {}
        }
    };
    let shown = tokio::time::timeout(Duration::from_secs(60), shown).await;
    shown.expect("the model is asked");
    // The text waits for the turn to take it.
    assert!(futures::poll!(&mut call).is_pending());
    drop(call);

    // Nothing else may use the chat before the end of the turn is in it.
    assert!(state.runtime.try_session_operation(session).is_err());
    let saved = tokio::time::timeout(
        Duration::from_secs(60),
        state.runtime.session_operation(session),
    );
    drop(saved.await.expect("the chat is free again"));
    let chat = state.runtime.session_detail(session).unwrap();
    assert_eq!(chat.last_turn_error.as_deref(), Some("interrupted"));
    let rows: Vec<_> = chat.transcript.iter().collect();
    let [asked, answered] = rows[..] else {
        panic!("{rows:?}");
    };
    assert!(asked.role == "user" && asked.text.ends_with("work"));
    let half = "Half an answer.\n\n[This reply was cut off before it finished.]";
    assert_eq!((&*answered.role, &*answered.text), ("assistant", half));
}
