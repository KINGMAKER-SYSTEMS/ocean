//! How often Ocean has woken a session in a row.

use super::*;
use ocean_protocol::{AssistantMessageEvent, StopReason};

pub(super) struct SaysDone;

#[async_trait]
impl ocean_protocol::Provider for SaysDone {
    async fn stream(
        &self,
        _: &Model,
        _: &ocean_protocol::Context,
        _: &ocean_protocol::StreamOptions,
    ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
        let done = AssistantMessageEvent::Done {
            reason: StopReason::Stop,
            message: scripted_assistant("done"),
        };
        Ok(Box::pin(futures::stream::iter([Ok(done)])))
    }
}

/// The word of a `Stop` hook is saved like a message, but it is nobody's.
#[tokio::test]
async fn only_a_word_from_somebody_starts_the_count_of_wakes_again() {
    let dir = tempfile::tempdir().unwrap();
    let hook = dir.path().join("hook.sh");
    let blocks_once = "case \"$(cat)\" in *'\"stop_hook_active\":true'*) exit 0 ;; esac\n\
        printf '{\"decision\":\"block\",\"reason\":\"run the tests\"}\\n'\n";
    std::fs::write(&hook, blocks_once).unwrap();
    let config = provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false);
    let config_dir = dir.path().join("config");
    std::fs::create_dir(&config_dir).unwrap();
    let mut runtime = runtime(config_dir, config);
    runtime.set_test_turn_provider(Arc::new(SaysDone));
    write_stop_hook(&runtime.config_dir, &hook, &[]);
    let id = SessionId::new_v4();
    let wakes_after = async |provenance: TurnProvenance, control: PromptControl| {
        let mut request = prompt_req("go on", Some(id));
        request.request_id = Some(RequestId::new_v4());
        request.cwd = dir.path().display().to_string();
        let lease = runtime.session_operation(id).await;
        if runtime.session_exists_with_lease(&lease).unwrap() {
            runtime
                .record_provenanced_turn_started_with_lease(
                    &lease,
                    request.request_id.unwrap(),
                    &request.prompt,
                    None,
                    provenance,
                )
                .unwrap();
        }
        let response = runtime.prompt_with_lease(request, control, &lease).await;
        assert!(response.ok, "{}", response.stderr);
        let chat = runtime.resting_chat(&lease).unwrap().unwrap();
        chat.turn.wakes
    };
    let control = || PromptControl::yolo(false);
    let steered = || {
        let inbox = Arc::new(ocean_runtime::SteeringInbox::new());
        let message = ocean_runtime::SteeringMessage {
            id: "steer".into(),
            text: "how is it going?".into(),
        };
        inbox.push(message).unwrap();
        control().with_steering(inbox)
    };

    let of = |origin: &str| TurnProvenance {
        origin: Some(origin.into()),
        ..Default::default()
    };
    let wake = || of(TURN_ORIGIN_WAKE);

    assert_eq!(wakes_after(Default::default(), control()).await, 0);
    assert_eq!(wakes_after(wake(), control()).await, 1);
    assert_eq!(wakes_after(wake(), control()).await, 2);
    let continued = wakes_after(of(TURN_ORIGIN_CONTINUATION), control()).await;
    assert_eq!(continued, 2);
    // A wake that waited for its provider goes on.
    let same_wake = TurnProvenance {
        goes_on: true,
        ..wake()
    };
    let session = session::load(&runtime.config_dir, id).unwrap();
    let request = session.durable_turn.unwrap().accepted_user_boundary;
    let goes_on = control().going_on_after(request);
    assert_eq!(wakes_after(same_wake, goes_on).await, 2);
    let session = session::load(&runtime.config_dir, id).unwrap();
    let saved = serde_json::to_string(&session.messages).unwrap();
    assert_eq!(saved.matches("run the tests").count(), 5, "{saved}");

    assert_eq!(wakes_after(wake(), steered()).await, 0);
    assert_eq!(wakes_after(wake(), control()).await, 1);
    assert_eq!(wakes_after(Default::default(), control()).await, 0);
}
